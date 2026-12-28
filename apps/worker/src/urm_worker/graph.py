"""Модель графа воркфлоу: pydantic-зеркало формата ``docs/ru/workflows.md``.

Граф приходит из API снимком и разбирается до исполнения: структурные ошибки
(дубли идентификаторов, висячие рёбра, недостижимые узлы, ветка без выхода)
должны отвергаться здесь, а не обнаруживаться на середине прогона. Союз по
``type`` с дискриминатором даёт точную ошибку на неизвестный вид узла.
Отдельного терминального узла ``end`` нет: ветка завершается, когда у узла нет
исходящих рёбер или ребро ведёт в ``null``.

Правила и порядок проверок совпадают с Rust-валидатором сохранения
(``apps/api/crates/urm-api/src/graph.rs``): один и тот же дефект даёт первое
сообщение на обеих сторонах, а кросс-языковая фикстура
``tests/fixtures/graph_diagnostics.json`` держит вердикты рядом. Проверка
выражений здесь **синтаксическая**: баланс разделителей, пустое bare-выражение
и запрещённый токен. Полный разбор Jinja2 владеет воркер на dry-run, поэтому
эта модель не парсит и не вычисляет выражения — она повторяет только
синтаксическую границу API, чтобы отвергнуть заведомо некорректное раньше.
"""

from __future__ import annotations

import json
import re
from collections.abc import Iterator, Mapping
from dataclasses import dataclass
from datetime import timedelta
from typing import TYPE_CHECKING, Annotated, Any, Literal, Self
from unicodedata import category
from uuid import UUID

from pydantic import (
    AfterValidator,
    BaseModel,
    ConfigDict,
    Field,
    StrictStr,
    TypeAdapter,
    field_validator,
    model_validator,
)

if TYPE_CHECKING:
    from urm_worker.expressions import StepReferences


class RetrySpec(BaseModel):
    """Повторы узла действия: сколько попыток и пауза между ними."""

    model_config = ConfigDict(extra="forbid")

    attempts: int = Field(default=1, ge=1)
    backoff: str | None = None


class Edge(BaseModel):
    """Ребро графа. ``from`` зарезервировано Python, поэтому поле — алиас.

    ``to`` обязателен и может быть ``null``: ``null`` завершает ветку.
    ``when`` — bare-выражение ветки условия; ребро без ``when`` — ветка по
    умолчанию, и такая ветка у узла с исходящими рёбрами ровно одна.
    """

    model_config = ConfigDict(populate_by_name=True, extra="forbid")

    from_: str = Field(alias="from")
    to: str | None
    when: Annotated[str | None, Field(exclude_if=lambda value: value is None)] = None


class NodeUi(BaseModel):
    """Необязательная визуальная позиция узла: конечные числовые ``x`` и ``y``.

    Позиция только визуальная: исполнение её не читает и порядок ``nodes`` не
    меняет. Строгий тип координаты повторяет Rust-валидатор — строка, ``null``
    или ``bool`` не проходят, а ``inf``/``nan`` отвергает ``allow_inf_nan``.
    """

    model_config = ConfigDict(extra="forbid")

    x: Annotated[float, Field(strict=True, allow_inf_nan=False)]
    y: Annotated[float, Field(strict=True, allow_inf_nan=False)]


def _readable_name(value: str | None) -> str:
    if value is None or not value.strip() or any(category(char) == "Cc" for char in value):
        raise ValueError("name must be non-blank and contain no control characters")
    return value


class _NodeBase(BaseModel):
    """Общее для всех узлов: идентификатор, визуальная позиция и запрет лишних ключей."""

    model_config = ConfigDict(extra="forbid")

    id: str
    ui: NodeUi | None = None
    name: Annotated[str | None, AfterValidator(_readable_name)] = Field(
        default=None, strict=True, max_length=160, exclude_if=lambda value: value is None
    )


class ActionNode(_NodeBase):
    """Действие плагина: имя по манифесту и входы, собранные из выражений."""

    type: Literal["action"] = "action"
    action: str
    inputs: dict[str, Any] = Field(default_factory=dict)
    on_fail: Literal["rollback", "pause", "continue", "fail"] | None = None
    retry: RetrySpec | None = None


class ConditionNode(_NodeBase):
    """Узел ветвления: выбирает исходящее ребро по ``when``.

    Собственного выражения у узла нет: предикаты живут на исходящих рёбрах, и
    та же форма ветвления доступна любому узлу.
    """

    type: Literal["condition"] = "condition"


class WaitNode(_NodeBase):
    """Ожидание момента или длительности, заданных выражением ``until``."""

    type: Literal["wait"] = "wait"
    until: str


class SetNode(_NodeBase):
    """Запись значений в контекст прогона."""

    type: Literal["set"] = "set"
    values: dict[str, Any] = Field(default_factory=dict)


class SubflowNode(_NodeBase):
    """Вызов другого шаблона одним узлом."""

    type: Literal["subflow"] = "subflow"
    template: str
    inputs: dict[str, Any] = Field(default_factory=dict)


class ApprovalNode(_NodeBase):
    """Ожидание сигнала от названных ролей или людей с необязательным таймаутом."""

    type: Literal["approval"] = "approval"
    assignees: str
    timeout: str | None = None


class InlineFormDefinition(BaseModel):
    model_config = ConfigDict(extra="forbid", serialize_by_alias=True)
    kind: Literal["inline"]
    schema_: dict[str, Any] = Field(alias="schema")


class CatalogFormDefinition(BaseModel):
    model_config = ConfigDict(extra="forbid")
    kind: Literal["catalog"]
    name: str = Field(pattern=r"^[a-z0-9]+(?:-[a-z0-9]+)*$", min_length=1, max_length=80)


FormDefinition = Annotated[
    InlineFormDefinition | CatalogFormDefinition, Field(discriminator="kind")
]


_POSITIVE_LITERAL_TIMEOUT_ERROR = "timeout must be a positive literal duration"

_DURATION_RE = re.compile(
    r"^P(?:(?P<days>\d+(?:\.\d+)?)D)?"
    r"(?:T(?:(?P<hours>\d+(?:\.\d+)?)H)?"
    r"(?:(?P<minutes>\d+(?:\.\d+)?)M)?"
    r"(?:(?P<seconds>\d+(?:\.\d+)?)S)?)?$"
)
_SHORT_DURATION_RE = re.compile(r"^(?P<value>\d+(?:\.\d+)?)(?P<unit>[smhd])$")


def parse_duration(text: str) -> timedelta | None:
    """Wait-node ISO duration subset; years and months are not fixed lengths."""
    match = _DURATION_RE.fullmatch(text)
    if match is None:
        return None
    parts = {name: value for name, value in match.groupdict().items() if value is not None}
    if not parts:
        return None
    return timedelta(
        days=float(parts.get("days", 0)),
        hours=float(parts.get("hours", 0)),
        minutes=float(parts.get("minutes", 0)),
        seconds=float(parts.get("seconds", 0)),
    )


def parse_delay(text: str) -> timedelta | None:
    """Literal duration syntax shared by wait, retry and late-form timeout."""
    duration = parse_duration(text)
    if duration is not None:
        return duration
    match = _SHORT_DURATION_RE.fullmatch(text)
    if match is None:
        return None
    factor = {"s": 1, "m": 60, "h": 3600, "d": 86400}[match.group("unit")]
    return timedelta(seconds=float(match.group("value")) * factor)


class FormCheck(BaseModel):
    model_config = ConfigDict(extra="forbid")
    id: str = Field(strict=True, pattern=r"^[a-z][a-z0-9_-]{0,79}$")
    action: str = Field(strict=True, min_length=1)
    inputs: dict[str, Any] = Field(default_factory=dict)
    when: str | None = Field(
        default=None, strict=True, min_length=1, exclude_if=lambda v: v is None
    )


class FormNode(_NodeBase):
    """Initiator answers a pinned form; no assignees or timeout branch."""

    type: Literal["form"] = "form"
    form: FormDefinition
    prefill: dict[str, Any] = Field(default_factory=dict, exclude_if=lambda v: not v)
    checks: list[FormCheck] = Field(default_factory=list, max_length=32, exclude_if=lambda v: not v)
    timeout: str | None = Field(default=None, strict=True, exclude_if=lambda value: value is None)

    @model_validator(mode="after")
    def _inline_schema(self) -> Self:
        # Contract imports Graph: resolve only after model construction, not
        # while either module is importing. Reuse the canonical scalar-or-string-list schema.
        from urm_worker.template_contract import (  # noqa: PLC0415 — break the graph/contract import cycle
            MAX_FORM_SCHEMA_BYTES,
            LaunchFormSchema,
        )

        if isinstance(self.form, InlineFormDefinition):
            schema = self.form.schema_
            if (
                len(json.dumps(schema, ensure_ascii=False, separators=(",", ":")).encode())
                > MAX_FORM_SCHEMA_BYTES
            ):
                raise ValueError("form schema exceeds 64 KiB")
            LaunchFormSchema.model_validate(schema)
        if len({check.id for check in self.checks}) != len(self.checks):
            raise ValueError("form check ids must be unique")
        return self

    @field_validator("timeout", mode="before")
    @classmethod
    def _positive_literal_timeout(cls, value: object) -> str:
        if not isinstance(value, str) or not value.isascii() or value.endswith("T"):
            raise ValueError(_POSITIVE_LITERAL_TIMEOUT_ERROR)
        try:
            duration = parse_delay(value)
        except (OverflowError, ValueError):
            raise ValueError(_POSITIVE_LITERAL_TIMEOUT_ERROR) from None
        if duration is None or duration <= timedelta(0):
            raise ValueError(_POSITIVE_LITERAL_TIMEOUT_ERROR)
        return value


class ParallelNode(_NodeBase):
    """Разветвление графа на параллельные ветки по исходящим рёбрам."""

    type: Literal["parallel"] = "parallel"


class JoinNode(_NodeBase):
    """Точка схождения параллельных веток перед продолжением графа."""

    type: Literal["join"] = "join"
    wait_for: Literal["all"] = "all"


#: Unknown node kinds fail parsing instead of silently doing nothing.
Node = Annotated[
    ActionNode
    | ConditionNode
    | WaitNode
    | SetNode
    | SubflowNode
    | ApprovalNode
    | FormNode
    | ParallelNode
    | JoinNode,
    Field(discriminator="type"),
]


_MAX_NOTIFICATION_ID_LENGTH = 64
_MAX_NOTIFICATION_SMTP_RECIPIENTS = 100


def _default_channels() -> list[Literal["portal", "smtp"]]:
    """Канал по умолчанию: правило доставляется в портал, внешний — явный."""
    return ["portal"]


def _notification_id(value: str) -> str:
    """Идентификатор правила: непустой, не длиннее 64, без управляющих знаков."""
    if (
        not value.strip()
        or len(value) > _MAX_NOTIFICATION_ID_LENGTH
        or any(category(char) == "Cc" for char in value)
    ):
        raise ValueError(
            "notification id must be non-blank, at most 64 characters, without control characters"
        )
    return value


def _notification_subject(value: str) -> str:
    """Тема — буквальный текст без подстановок и управляющих знаков."""
    if (
        not value.strip()
        or any(category(char) == "Cc" for char in value)
        or "{{" in value
        or "{%" in value
    ):
        raise ValueError(
            "notification subject must be non-blank literal text without control characters "
            "or template expressions"
        )
    return value


def _notification_body(value: str) -> str:
    """Текст — буквальный, перенос строки и табуляция допустимы, подстановки нет."""
    if any(category(char) == "Cc" and char not in "\n\t" for char in value) or (
        "{{" in value or "{%" in value
    ):
        raise ValueError(
            "notification body must be literal text without template expressions and no "
            "control characters other than newline or tab"
        )
    return value


class NotificationRecipients(BaseModel):
    """Получатели правила: инициатор по умолчанию плюс явные UUID, без дублей."""

    model_config = ConfigDict(extra="forbid")

    initiator: bool = True
    principal_ids: list[UUID] = Field(default_factory=list, max_length=100)

    @field_validator("principal_ids")
    @classmethod
    def _unique(cls, value: list[UUID]) -> list[UUID]:
        if len(set(value)) != len(value):
            raise ValueError("principal_ids must be unique")
        return value


class NotificationSmtp(BaseModel):
    """Внешний канал правила: закреплённый источник и явные адреса.

    Адреса — обычные строки-адреса: синтаксис проверяет гейт сохранения API,
    воркер правила уведомлений не исполняет и адрес к учётной записи не
    отображает. Уникальность без учёта регистра повторяет вердикт API.
    """

    model_config = ConfigDict(extra="forbid")

    source_id: UUID
    recipients: list[str] = Field(min_length=1, max_length=_MAX_NOTIFICATION_SMTP_RECIPIENTS)

    @field_validator("recipients")
    @classmethod
    def _unique(cls, value: list[str]) -> list[str]:
        folded = [item.strip().casefold() for item in value]
        if any(not item for item in folded) or len(set(folded)) != len(folded):
            raise ValueError("recipients must be non-blank and unique")
        return value


class NotificationRule(BaseModel):
    """Правило уведомления: портал и/или SMTP; канал ``smtp`` несёт конфигурацию."""

    model_config = ConfigDict(extra="forbid")

    id: Annotated[str, AfterValidator(_notification_id)]
    event: Literal["run.succeeded", "run.failed", "run.canceled"]
    subject: Annotated[str, AfterValidator(_notification_subject)] = Field(max_length=160)
    body: Annotated[str, AfterValidator(_notification_body)] = Field(max_length=4000)
    recipients: NotificationRecipients = Field(default_factory=NotificationRecipients)
    channels: list[Literal["portal", "smtp"]] = Field(
        default_factory=_default_channels, min_length=1, max_length=2
    )
    smtp: NotificationSmtp | None = Field(default=None, exclude_if=lambda value: value is None)

    @model_validator(mode="after")
    def _check_delivery_targets(self) -> Self:
        """``initiator: false`` без явных получателей не доставляет в портал.

        Проверка нужна только когда портал выбран: правило, которое шлёт лишь
        SMTP, называет получателей явными адресами, и пустая портал-аудитория
        для него не ошибка.
        """
        self._check_unique_channels()
        if ("smtp" in self.channels) != (self.smtp is not None):
            raise ValueError(
                "smtp configuration must be present exactly when its channel is selected"
            )
        if (
            "portal" in self.channels
            and not self.recipients.initiator
            and not self.recipients.principal_ids
        ):
            raise ValueError("recipients must name at least one principal when initiator is false")
        return self

    def _check_unique_channels(self) -> None:
        if len(set(self.channels)) != len(self.channels):
            raise ValueError("channels must be unique")


class ResourceContextAcceptance(BaseModel):
    """One provider and resource type accepted by a contextual launch."""

    model_config = ConfigDict(extra="forbid")

    provider_kind: StrictStr
    resource_type: StrictStr

    @field_validator("provider_kind", "resource_type")
    @classmethod
    def _resource_name(cls, value: str) -> str:
        # Import lazily: the plugin loader itself imports the graph contract.
        from urm_worker.plugins.resources import ResourceName  # noqa: PLC0415

        return TypeAdapter(ResourceName).validate_python(value)


_RESOURCE_BINDING_NAME_PATTERN = r"^[A-Za-z_][A-Za-z0-9_]{0,79}$"


class ResourceContextBindings(BaseModel):
    """Distinct launch-form fields holding the three identity scalars."""

    model_config = ConfigDict(extra="forbid")

    source_id: StrictStr = Field(pattern=_RESOURCE_BINDING_NAME_PATTERN)
    resource_type: StrictStr = Field(pattern=_RESOURCE_BINDING_NAME_PATTERN)
    external_id: StrictStr = Field(pattern=_RESOURCE_BINDING_NAME_PATTERN)

    @model_validator(mode="after")
    def _distinct(self) -> Self:
        names = (self.source_id, self.resource_type, self.external_id)
        if len(set(names)) != len(names):
            raise ValueError("resource context bindings must be distinct")
        return self


class ResourceLaunchContract(BaseModel):
    """Publication-owned context metadata carried in the frozen graph."""

    model_config = ConfigDict(extra="forbid")

    accepts: list[ResourceContextAcceptance] = Field(min_length=1)
    bindings: ResourceContextBindings
    plan_nodes: list[StrictStr]

    @model_validator(mode="after")
    def _unique_declarations(self) -> Self:
        pairs = {(entry.provider_kind, entry.resource_type) for entry in self.accepts}
        if len(pairs) != len(self.accepts):
            raise ValueError("resource context accepted pairs must be unique")
        if any(not node.strip() for node in self.plan_nodes) or len(set(self.plan_nodes)) != len(
            self.plan_nodes
        ):
            raise ValueError("resource context plan nodes must be nonblank and unique")
        return self


class Graph(BaseModel):
    """Валидированный граф: точка старта, узлы и рёбра.

    Проверки после разбора повторяют требования §3.4; граф, который нельзя
    исполнить, отвергается до запуска, а сообщение называет конкретный узел или
    ребро, чтобы редактор мог показать место ошибки.
    """

    model_config = ConfigDict(extra="forbid")

    schema_version: Annotated[int, Field(strict=True, ge=1, le=1)]
    start: str
    nodes: list[Node]
    edges: list[Edge]
    # Historical graph payloads remain decodable; new intake requires metadata.
    launch_form: Annotated[
        InlineFormDefinition | CatalogFormDefinition | None, Field(discriminator="kind")
    ] = Field(default=None, exclude_if=lambda value: value is None)
    resource_context: ResourceLaunchContract | None = Field(
        default=None, exclude_if=lambda value: value is None
    )
    # Preflight declarations are executed by the API before a run exists; the
    # worker decodes the same frozen document and does not re-run them.
    launch_checks: list[dict[str, Any]] = Field(
        default_factory=list, max_length=32, exclude_if=lambda value: not value
    )
    # Правила уведомлений не исполняются воркером: поле разбирается и
    # сохраняется как метаданные, но путь запуска его не читает.
    notifications: list[NotificationRule] = Field(
        default_factory=list, max_length=20, exclude_if=lambda value: not value
    )
    #: Выходы процесса: выражения, вычисляемые против контекста завершённого
    #: прогона, и их закрытая схема. Пустой ``outputs`` без схемы — процесс без
    #: выходов; непустые выходы обязаны иметь схему.
    outputs: dict[str, Any] = Field(default_factory=dict, exclude_if=lambda value: not value)
    outputs_schema: dict[str, Any] | None = Field(
        default=None, exclude_if=lambda value: value is None
    )

    @model_validator(mode="after")
    def _validate_structure(self) -> Self:
        """Проверить связность и форму графа после разбора узлов и рёбер."""
        seen = self._checked_ids()
        self._check_edge_references(seen)
        for edge in self.edges:
            # Отсутствие ``when`` — ветка по умолчанию; явный ``null`` — ошибка.
            if "when" in edge.model_fields_set and edge.when is None:
                raise ValueError(f"ребро из '{edge.from_}': when должен быть строкой, а не null")
        self._check_reachable()
        for node in self.nodes:
            self._check_outgoing(node)
        self._check_parallel_regions()
        self._check_termination()
        self._check_expressions()
        self._check_outputs()
        self._check_notification_ids()
        self._check_resource_context()
        return self

    @field_validator("resource_context", mode="before")
    @classmethod
    def _resource_context_not_null(cls, value: object) -> object:
        if value is None:
            raise ValueError("resource context must be an object")
        return value

    def _check_resource_context(self) -> None:
        contract = self.resource_context
        if contract is None:
            return
        if self.launch_form is None:
            raise ValueError("resource context requires a launch form")
        if isinstance(self.launch_form, InlineFormDefinition):
            self.validate_resource_context_form(self.launch_form.schema_)
        by_id = {node.id: node for node in self.nodes}
        for node_id in contract.plan_nodes:
            node = by_id.get(node_id)
            if not isinstance(node, ActionNode) or node.action != "resource.plan":
                raise ValueError("resource context plan node must be a local resource.plan action")
            self._check_resource_plan(node, contract.bindings)

    def validate_resource_context_form(self, schema: Mapping[str, Any]) -> None:
        """Validate the resolved launch form when its catalog schema is available."""
        if self.resource_context is None:
            return
        # The template contract imports this graph.
        from urm_worker.template_contract import LaunchFormSchema  # noqa: PLC0415

        form = LaunchFormSchema.model_validate(schema)
        for name in self.resource_context.bindings.model_dump().values():
            prop = form.properties.get(name)
            if prop is None or prop.type != "string" or prop.secret:
                raise ValueError("resource context binding requires a nonsecret string form field")

    @staticmethod
    def _check_resource_plan(node: ActionNode, bindings: ResourceContextBindings) -> None:
        # The plugin loader imports this graph.
        from urm_worker.plugins.resources import ResourceGuarantee, ResourceName  # noqa: PLC0415

        operation = node.inputs.get("operation")
        guarantee = node.inputs.get("required_guarantee")
        try:
            TypeAdapter(ResourceName).validate_python(operation)
            TypeAdapter(ResourceGuarantee).validate_python(guarantee)
        except ValueError:
            raise ValueError(
                "resource context plan operation and guarantee must be literals"
            ) from None
        target = node.inputs.get("target")
        if (
            not isinstance(target, dict)
            or set(target) != {"kind", "ref"}
            or target["kind"] != "object"
        ):
            raise ValueError("resource context plan requires an object target")
        ref = target["ref"]
        if not isinstance(ref, dict) or set(ref) != {"source_id", "resource_type", "external_id"}:
            raise ValueError("resource context plan requires an exact object reference")
        for key, name in bindings.model_dump().items():
            value = ref[key]
            if (
                not isinstance(value, str)
                or re.fullmatch(r"\s*\{\{\s*form\." + re.escape(name) + r"\s*\}\}\s*", value)
                is None
            ):
                raise ValueError(
                    "resource context identity must directly reference bound form fields"
                )

    def _check_notification_ids(self) -> None:
        """Отвергнуть повторяющиеся идентификаторы правил уведомлений."""
        seen: set[str] = set()
        for rule in self.notifications:
            if rule.id in seen:
                raise ValueError(f"дублирующийся id уведомления '{rule.id}'")
            seen.add(rule.id)

    def _checked_ids(self) -> set[str]:
        """Идентификаторы узлов без дублей; дубль и отсутствие ``start`` — ошибка."""
        seen: set[str] = set()
        for node in self.nodes:
            if node.id in seen:
                raise ValueError(f"дублирующийся узел '{node.id}'")
            seen.add(node.id)

        if self.start not in seen:
            raise ValueError(f"start '{self.start}' не существует")
        return seen

    def _check_edge_references(self, seen: set[str]) -> None:
        """Отвергнуть рёбра, ссылающиеся на неизвестные узлы.

        ``to: null`` — терминальное ребро без узла, оно допустимо.
        """
        for edge in self.edges:
            if edge.from_ not in seen:
                raise ValueError(f"ребро ссылается на несуществующий узел '{edge.from_}'")
            if edge.to is not None and edge.to not in seen:
                raise ValueError(f"ребро ссылается на несуществующий узел '{edge.to}'")

    def _check_reachable(self) -> None:
        """Отвергнуть узлы, недостижимые из ``start``."""
        reachable = self._reachable_from_start()
        for node in self.nodes:
            if node.id not in reachable:
                raise ValueError(f"узел '{node.id}' недостижим из start")

    def _check_outgoing(self, node: Node) -> None:
        """Проверить форму исходящих рёбер.

        Обычные узлы имеют не более одного безусловного ребра; ``parallel``
        требует 2+ безусловных веток, ведущих в разные узлы.
        """
        outgoing = self.outgoing(node.id)
        if isinstance(node, ParallelNode):
            self._check_parallel_outgoing(node, outgoing)
            return
        defaults = [edge for edge in outgoing if edge.when is None]
        if len(defaults) > 1:
            raise ValueError(f"узел '{node.id}' имеет более одного ребра по умолчанию")
        if not defaults and outgoing:
            raise ValueError(f"узел '{node.id}' должен иметь безусловное ребро по умолчанию")

    @staticmethod
    def _check_parallel_outgoing(node: ParallelNode, outgoing: list[Edge]) -> None:
        min_parallel_branches = 2
        if len(outgoing) < min_parallel_branches:
            raise ValueError(f"узел '{node.id}' (parallel) требует минимум 2 ветки")
        targets: set[str] = set()
        for edge in outgoing:
            if edge.when is not None:
                raise ValueError(f"рёбра parallel-узла '{node.id}' должны быть безусловными")
            if edge.to is None:
                raise ValueError(f"рёбра parallel-узла '{node.id}' должны вести в узел")
            if edge.to in targets:
                raise ValueError(f"ветки parallel-узла '{node.id}' должны вести в разные узлы")
            targets.add(edge.to)

    def _check_parallel_regions(self) -> None:
        """Проверить корректность областей parallel: без петель к развилке и множества join."""
        node_types = {node.id: node.type for node in self.nodes}
        for node in self.nodes:
            if node.type != "parallel":
                continue
            joins: set[str] = set()
            for edge in self.outgoing(node.id):
                if edge.to is not None:
                    joins.update(self._parallel_branch_joins(edge.to, node.id, node_types))
            if len(joins) > 1:
                raise ValueError(
                    f"ветки parallel-узла '{node.id}' не могут сходиться в нескольких join"
                )

    def _parallel_branch_joins(
        self, entry: str, fork_id: str, node_types: Mapping[str, str]
    ) -> set[str]:
        """Собрать первые join на путях ветки, не обходя рёбра из этих join."""
        loop_error = f"ветка parallel-узла '{fork_id}' не должна возвращаться в развилку"
        if entry == fork_id:
            raise ValueError(loop_error)
        joins: set[str] = set()
        visited = {entry}
        stack = [entry]
        while stack:
            cur = stack.pop()
            if node_types.get(cur) == "join":
                joins.add(cur)
                continue
            for edge in self.outgoing(cur):
                target = edge.to
                if target == fork_id:
                    raise ValueError(loop_error)
                if target is not None and target not in visited:
                    visited.add(target)
                    stack.append(target)
        return joins

    def _check_termination(self) -> None:
        """Отвергнуть замкнутый цикл: у каждого узла есть путь к завершению.

        Терминал — узел без исходящих рёбер или узел с ребром ``to: null``.
        Обратный обход от терминалов помечает всё, что может завершиться;
        непомеченный узел — замкнутый цикл, из которого прогон не выйдет.
        """
        exits = {edge.from_ for edge in self.edges if edge.to is None}
        outgoing_from = {edge.from_ for edge in self.edges}
        exits |= {node.id for node in self.nodes if node.id not in outgoing_from}
        changed = True
        while changed:
            changed = False
            for edge in self.edges:
                if edge.to in exits and edge.from_ not in exits:
                    exits.add(edge.from_)
                    changed = True
        for node in self.nodes:
            if node.id not in exits:
                raise ValueError(f"узел '{node.id}' не имеет пути к завершению")

    def _check_expressions(self) -> None:
        """Проверить синтаксис выражений узлов, рёбер и выходов процесса.

        Выражения узлов — шаблоны или литералы; ``when`` ребра — bare-выражение,
        в котором шаблонные разделители недопустимы; выходы процесса — шаблоны
        или литералы, вычисляемые после обхода.
        """
        for node in self.nodes:
            for expression, blank_is_invalid in _node_expressions(node):
                detail = _expression_detail(
                    expression, blank_is_invalid=blank_is_invalid, bare=False
                )
                if detail is not None:
                    raise ValueError(f"узел '{node.id}' содержит некорректное выражение: {detail}")

        self._check_output_expressions()
        self._check_edge_expressions()

    def _check_output_expressions(self) -> None:
        for name, value in self.outputs.items():
            if not isinstance(value, str):
                continue
            detail = _expression_detail(value, blank_is_invalid=False, bare=False)
            if detail is not None:
                raise ValueError(f"выход '{name}' содержит некорректное выражение: {detail}")

    def _check_edge_expressions(self) -> None:
        for edge in self.edges:
            if edge.when is None:
                continue
            detail = _expression_detail(edge.when, blank_is_invalid=True, bare=True)
            if detail is not None:
                raise ValueError(
                    f"ребро, ведущее в '{edge.to}', содержит некорректное выражение: {detail}"
                )

    def _check_outputs(self) -> None:
        """Выходы процесса — подмножество объявленной закрытой схемы.

        Повторяет публикационную проверку API: выходы объявляются в
        ``properties``, обязательные поля присутствуют, литералы проходят тип
        схемы, секретные выходы не поддерживаются.
        """
        from urm_worker.template_contract import LaunchFormSchema  # noqa: PLC0415 — разрыв цикла

        if not self.outputs:
            if self.outputs_schema is None:
                return
            schema = LaunchFormSchema.model_validate(self.outputs_schema)
            if any(prop.secret for prop in schema.properties.values()):
                raise ValueError("secret outputs are unsupported")
            missing = [name for name in schema.required if name not in self.outputs]
            if missing:
                raise ValueError(f"required output '{missing[0]}' is missing")
            return
        if self.outputs_schema is None:
            raise ValueError("nonempty outputs require outputs_schema")
        schema = LaunchFormSchema.model_validate(self.outputs_schema)
        if any(prop.secret for prop in schema.properties.values()):
            raise ValueError("secret outputs are unsupported")
        for name, value in self.outputs.items():
            prop = schema.properties.get(name)
            if prop is None:
                raise ValueError(f"undeclared output '{name}'")
            if not _is_expression_value(value):
                prop.validate_value(value)
        missing = [name for name in schema.required if name not in self.outputs]
        if missing:
            raise ValueError(f"required output '{missing[0]}' is missing")

    def _reachable_from_start(self) -> set[str]:
        """Множество узлов, достижимых из ``start`` по любым рёбрам.

        ``to: null`` завершает ветку и не добавляет узел.
        """
        reachable = {self.start}
        pending = [self.start]
        while pending:
            current = pending.pop()
            for edge in self.edges:
                if edge.from_ == current and edge.to is not None and edge.to not in reachable:
                    reachable.add(edge.to)
                    pending.append(edge.to)
        return reachable

    def node(self, node_id: str) -> Node:
        """Найти узел по идентификатору; неизвестный — ошибка вызова."""
        for node in self.nodes:
            if node.id == node_id:
                return node
        raise KeyError(node_id)

    def outgoing(self, node_id: str) -> list[Edge]:
        """Исходящие рёбра в порядке объявления.

        Порядок значим: интерпретатор берёт первое ребро с истинным ``when``.
        """
        return [edge for edge in self.edges if edge.from_ == node_id]


@dataclass(frozen=True)
class StepBindingSite:
    """An intake-only read with an escaped JSON pointer and its execution phase."""

    pointer: str
    references: StepReferences
    node: Node | None
    input_path: tuple[str, ...] | None


def _collect_node_binding_sites(
    node: Node,
    index: int,
    dominators: Mapping[str, set[str]],
    producers: set[str],
) -> list[StepBindingSite]:
    sites: list[StepBindingSite] = []
    for path, text in _string_paths(node.model_dump(mode="json", by_alias=True)):
        bare = isinstance(node, FormNode) and path[0] == "checks" and path[-1] == "when"
        references = _site_references(text, f"/nodes/{index}{_pointer(path)}", expression=bare)
        if not references.paths:
            continue
        _check_step_availability(
            references,
            dominators[node.id] - {node.id},
            producers,
            f"/nodes/{index}{_pointer(path)}",
        )
        input_path = None
        if isinstance(node, FormNode):
            input_path = path
        elif path[0] == "inputs":
            input_path = path[1:]
        sites.append(
            StepBindingSite(
                f"/nodes/{index}{_pointer(path)}",
                references,
                node,
                input_path,
            )
        )
    return sites


def _collect_edge_binding_site(
    edge: Edge,
    index: int,
    dominators: Mapping[str, set[str]],
    producers: set[str],
) -> StepBindingSite | None:
    if edge.when is None:
        return None
    pointer = f"/edges/{index}/when"
    references = _site_references(edge.when, pointer, expression=True)
    available = dominators[edge.from_]
    _check_step_availability(references, available, producers, pointer)
    if references.paths:
        return StepBindingSite(pointer, references, None, None)
    return None


def step_binding_sites(graph: Graph) -> list[StepBindingSite]:
    """Check start-based dominators, independently of array order or guard truth.

    Publication and snapshot validation use the same structural proof.
    """
    dominators = _structural_dominators(graph)
    producers = {
        node.id
        for node in graph.nodes
        if isinstance(node, (FormNode, SubflowNode))
        or (isinstance(node, ActionNode) and node.on_fail not in ("continue", "pause"))
    }
    sites: list[StepBindingSite] = []
    for index, node in enumerate(graph.nodes):
        sites.extend(_collect_node_binding_sites(node, index, dominators, producers))
    for index, edge in enumerate(graph.edges):
        edge_site = _collect_edge_binding_site(edge, index, dominators, producers)
        if edge_site is not None:
            sites.append(edge_site)
    # Process outputs are evaluated after the walk, not at a node read; their
    # bindings are validated at execution (and statically by API publication).
    metadata = graph.model_dump(mode="json", by_alias=True, exclude={"nodes", "edges", "outputs"})
    for path, text in _string_paths(metadata):
        references = _site_references(text, _pointer(path))
        _check_step_availability(references, set(), producers, _pointer(path))
    return sites


def _site_references(text: str, pointer: str, *, expression: bool = False) -> StepReferences:
    # Intake only: importing the engine while decoding Graph in the Temporal
    # sandbox would bypass run_template's existing deterministic passthrough.
    from urm_worker.expressions import step_references  # noqa: PLC0415

    try:
        return step_references(text, expression=expression)
    except ValueError as error:
        raise ValueError(f"{pointer}: {error}") from None


def _check_step_availability(
    references: StepReferences, available: set[str], producers: set[str], pointer: str
) -> None:
    for path in sorted(references.paths):
        if path[0] not in available or path[0] not in producers:
            raise ValueError(
                f"{pointer}: steps_reference: producer '{path[0]}' is not guaranteed at this read"
            )


def _converge_dominators(
    dominators: dict[str, set[str]],
    predecessors: Mapping[str, set[str]],
    node_ids: list[str],
) -> None:
    """Intersect predecessor guarantees to a fixed point, leaving the entry unchanged."""
    changed = True
    while changed:
        changed = False
        for node_id in node_ids:
            parents = predecessors[node_id]
            common = (
                set.intersection(*(dominators[parent] for parent in parents)) if parents else set()
            )
            updated = common | {node_id}
            if updated != dominators[node_id]:
                dominators[node_id] = updated
                changed = True


def _structural_dominators(graph: Graph) -> dict[str, set[str]]:
    ids = {node.id for node in graph.nodes}
    dominators = {node_id: {node_id} if node_id == graph.start else ids.copy() for node_id in ids}
    predecessors = {node_id: set[str]() for node_id in ids}
    for edge in graph.edges:
        if edge.to is not None:
            predecessors[edge.to].add(edge.from_)
    _converge_dominators(dominators, predecessors, sorted(ids - {graph.start}))
    join_extras = _join_guaranteed_nodes(graph, dominators)
    if not join_extras:
        return dominators
    for dom_set in dominators.values():
        inherited: set[str] = set()
        for ancestor in dom_set:
            bonus = join_extras.get(ancestor)
            if bonus:
                inherited.update(bonus)
        dom_set.update(inherited)
    return dominators


def _branch_region(graph: Graph, entry: str, join_id: str) -> set[str]:
    """Collect nodes reachable from the branch entry without walking past its target join."""
    region = {entry}
    stack = [entry]
    while stack:
        cur = stack.pop()
        if cur == join_id:
            continue
        for edge in graph.outgoing(cur):
            if edge.to is not None and edge.to not in region:
                region.add(edge.to)
                stack.append(edge.to)
    return region


def _branch_dominates_target(graph: Graph, entry: str, join_id: str) -> set[str]:
    region = _branch_region(graph, entry, join_id)
    if join_id not in region:
        return set()
    predecessors = {nid: set[str]() for nid in region}
    for edge in graph.edges:
        target = edge.to
        if (
            target is not None
            and target in region
            and edge.from_ in region
            and edge.from_ != join_id
        ):
            predecessors[target].add(edge.from_)
    doms = {nid: ({nid} if nid == entry else set(region)) for nid in region}
    _converge_dominators(doms, predecessors, [nid for nid in region if nid != entry])
    return doms[join_id]


def _join_guaranteed_nodes(graph: Graph, dominators: Mapping[str, set[str]]) -> dict[str, set[str]]:
    joins = {node.id for node in graph.nodes if node.type == "join"}
    extra: dict[str, set[str]] = {}
    for node in graph.nodes:
        if node.type != "parallel":
            continue
        for join_id in joins:
            if node.id not in dominators.get(join_id, set()):
                continue
            bucket = extra.setdefault(join_id, set())
            for edge in graph.outgoing(node.id):
                if edge.to is not None:
                    bucket.update(_branch_dominates_target(graph, edge.to, join_id))
    return extra


def _pointer(path: tuple[str, ...]) -> str:
    return "".join("/" + key.replace("~", "~0").replace("/", "~1") for key in path)


def _string_paths(
    value: object, path: tuple[str, ...] = ()
) -> Iterator[tuple[tuple[str, ...], str]]:
    if isinstance(value, str):
        yield path, value
    elif isinstance(value, dict):
        for key, child in value.items():
            yield from _string_paths(child, (*path, key))
    elif isinstance(value, list):
        for index, child in enumerate(value):
            yield from _string_paths(child, (*path, str(index)))


def _node_expressions(node: Node) -> list[tuple[str, bool]]:
    """Строки узла, которые Rust-валидатор проверяет синтаксически.

    Второй элемент пары — проверять ли пустую строку: литерал или выражение во
    ``inputs``/``values`` может быть пустым, а предикат ребра — нет.
    """
    expressions: list[tuple[str, bool]] = []
    if isinstance(node, WaitNode):
        expressions.append((node.until, False))
    elif isinstance(node, ApprovalNode):
        expressions.append((node.assignees, False))

    containers: list[dict[str, Any]] = []
    if isinstance(node, (ActionNode, SubflowNode)):
        containers.append(node.inputs)
    elif isinstance(node, SetNode):
        containers.append(node.values)
    elif isinstance(node, FormNode):
        containers.append(node.prefill)
        for check in node.checks:
            containers.append(check.inputs)
            if check.when is not None:
                expressions.append((check.when, True))
    for container in containers:
        expressions.extend((text, False) for text in _strings_in(container))
    return expressions


def _strings_in(value: object) -> Iterator[str]:
    """Все строки значения рекурсивно: словари и списки обходятся вглубь."""
    if isinstance(value, str):
        yield value
    elif isinstance(value, dict):
        for item in value.values():
            yield from _strings_in(item)
    elif isinstance(value, list):
        for item in value:
            yield from _strings_in(item)


def _expression_detail(
    expression: str, *, blank_is_invalid: bool, bare: bool = False
) -> str | None:
    """Первое синтаксическое нарушение выражения, иначе ``None``.

    Это граница API, а не разбор Jinja2: считаются только разделители, пустое
    bare-выражение и запрещённый токен. Порядок веток задаёт стабильное первое
    сообщение и совпадает с Rust-валидатором. ``bare`` — предикат ребра: в нём
    шаблонные разделители ``{{``/``}}``/``{%``/``%}`` запрещены целиком.
    """
    if bare and any(token in expression for token in ("{{", "}}", "{%", "%}")):
        return "bare expressions must not use template delimiters"
    if expression.count("{{") != expression.count("}}"):
        return "не сбалансированы разделители '{{' и '}}'"
    if expression.count("{%") != expression.count("%}"):
        return "не сбалансированы разделители '{%' и '%}'"
    if blank_is_invalid and not expression.strip():
        return "выражение не может быть пустым"
    if "__" in expression:
        return "запрещённый токен '__' в выражении"
    return None


def _is_expression_value(value: object) -> bool:
    """A string carrying template delimiters is an expression, not a literal."""
    return isinstance(value, str) and any(token in value for token in ("{{", "{%"))
