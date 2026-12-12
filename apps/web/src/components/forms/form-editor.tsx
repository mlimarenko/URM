import { ArrowUp, ArrowDown, ChevronDown, Plus, Trash2 } from 'lucide-react';
import { useState } from 'react';
import type { MessageKey } from '@/i18n/messages';
import { useText } from '@/i18n/messages';
import { Input } from '@/components/ui/input';
import { Textarea } from '@/components/ui/textarea';
import { Button } from '@/components/ui/button';
import { Checkbox } from '@/components/ui/checkbox';
import { EnumSelect } from './enum-select';
import { SchemaForm } from './schema-form';
import { ResourceChoicePicker } from './resource-choice-picker';
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from '@/components/ui/select';
import {
  FORM_FIELD_LIMIT,
  changeFieldKind,
  fieldOptions,
  newFormField,
  updateFormField,
  visibilityControllers,
  draftComparisonFields,
  formSchemaFromDraft,
  type FormDraft,
  type FormFieldDraft,
  type FormFieldKind,
} from './form-editor-model';
import {
  formComparison,
  whenOperators,
  whenLiteral,
  whenLiteralText,
  initialWhenLiteral,
  type WhenOperator,
  type ComparisonField,
} from './form-comparison';
import { schemaObject, enumLabels, formState } from './schema-model';

const FIELD_NAME_MAX = 80;
const FIELD_TITLE_MAX = 160;
const DESCRIPTION_MAX = 1000;

const labelClass = 'text-[11px] uppercase tracking-wider text-muted-foreground';

const FIELD_KINDS: readonly { value: FormFieldKind; labelKey: MessageKey }[] = [
  { value: 'text', labelKey: 'formFieldKindText' },
  { value: 'email', labelKey: 'formFieldKindEmail' },
  { value: 'date', labelKey: 'formFieldKindDate' },
  { value: 'secret', labelKey: 'formFieldKindSecret' },
  { value: 'select', labelKey: 'formFieldKindSelect' },
  { value: 'checkbox', labelKey: 'formFieldKindCheckbox' },
  { value: 'number', labelKey: 'formFieldKindNumber' },
  { value: 'integer', labelKey: 'formFieldKindInteger' },
  { value: 'list', labelKey: 'formFieldKindList' },
];

/** Значение по умолчанию: неприменимо к секретам, иначе — по типу поля. */
interface DefaultValueProps {
  field: FormFieldDraft;
  readOnly: boolean;
  onChange: (field: FormFieldDraft) => void;
}

function defaultInputType(kind: FormFieldKind): 'number' | 'date' | 'email' | 'text' {
  if (kind === 'number' || kind === 'integer') return 'number';
  if (kind === 'date' || kind === 'email') return kind;
  return 'text';
}

function DefaultValueInput({ field, readOnly, onChange }: Readonly<DefaultValueProps>) {
  const t = useText();
  if (field.kind === 'list')
    return (
      <fieldset disabled={readOnly}>
        <SchemaForm
          schema={{
            type: 'object',
            properties: {
              value: {
                type: 'array',
                title: t('formFieldDefaultValue'),
                items: {
                  type: 'string',
                  ...(fieldOptions(field).length ? { enum: fieldOptions(field) } : {}),
                  ...(field.optionLabels
                    ? { 'x-urm-enum-labels': field.optionLabels.split('\n') }
                    : {}),
                },
                maxItems: field.maxItems === '' ? 100 : Number(field.maxItems),
              },
            },
          }}
          value={{ value: field.listDefault }}
          secretNames={[]}
          attempted={false}
          onChange={(next) => {
            onChange({
              ...field,
              listDefault: Array.isArray(next.value) ? (next.value as string[]) : [],
            });
          }}
        />
      </fieldset>
    );
  if (field.kind === 'checkbox')
    return (
      <label className="flex items-center gap-2 text-xs text-foreground">
        <Checkbox
          aria-label={t('formFieldDefaultValue')}
          checked={field.defaultValue === 'true'}
          disabled={readOnly}
          onCheckedChange={(next) => {
            onChange({ ...field, defaultValue: next === true ? 'true' : 'false' });
          }}
        />
        {t('formFieldDefaultValue')}
      </label>
    );
  if (field.kind === 'select')
    return (
      <EnumSelect
        options={fieldOptions(field)}
        labels={field.optionLabels ? field.optionLabels.split('\n') : undefined}
        value={field.defaultValue}
        disabled={readOnly}
        label={t('formFieldDefaultValue')}
        placeholder={t('formFieldDefaultValue')}
        onChange={(value) => {
          onChange({ ...field, defaultValue: value });
        }}
      />
    );
  return (
    <Input
      aria-label={t('formFieldDefaultValue')}
      type={defaultInputType(field.kind)}
      step={field.kind === 'integer' ? 1 : 'any'}
      disabled={readOnly}
      value={field.defaultValue}
      onChange={(event) => {
        onChange({ ...field, defaultValue: event.target.value });
      }}
    />
  );
}

function DefaultValueControl({ field, readOnly, onChange }: Readonly<DefaultValueProps>) {
  const t = useText();
  const checked = field.hasDefault;
  return (
    <div className="flex flex-wrap items-end gap-3">
      <label className="flex items-center gap-2 text-xs text-foreground">
        <Checkbox
          aria-label={t('formFieldHasDefault')}
          checked={checked}
          disabled={readOnly}
          onCheckedChange={(next) => {
            onChange({ ...field, hasDefault: next === true });
          }}
        />
        {t('formFieldHasDefault')}
      </label>
      {checked ? (
        <div className="min-w-40 flex-1">
          <DefaultValueInput field={field} readOnly={readOnly} onChange={onChange} />
        </div>
      ) : null}
    </div>
  );
}

function visibilityChoices(controller: ComparisonField | undefined) {
  if (controller?.schema?.type === 'boolean') return ['True', 'False'];
  const schema =
    controller?.schema?.type === 'array'
      ? schemaObject(controller.schema.items)
      : controller?.schema;
  return Array.isArray(schema?.enum) ? schema.enum.map(String) : null;
}

function initialVisibility(controller: ComparisonField | undefined) {
  return {
    field: controller?.name ?? '',
    operator: controller ? whenOperators(controller)[0] : '==',
    literal: controller ? (whenLiteral(controller, initialWhenLiteral(controller)) ?? '') : '',
  };
}

function VisibilityLiteralControl({
  draft,
  field,
  readOnly,
  onChange,
  controller,
}: Readonly<DefaultValueProps & { draft: FormDraft; controller: ComparisonField | undefined }>) {
  const t = useText();
  const condition = schemaObject(field.visibleIf);
  const literalSchema =
    controller?.schema?.type === 'array'
      ? schemaObject(controller.schema.items)
      : controller?.schema;
  const choices = visibilityChoices(controller);
  const labels = literalSchema ? enumLabels(literalSchema) : undefined;
  const value = condition?.literal;
  const literal =
    typeof value === 'string' || typeof value === 'number' || typeof value === 'boolean'
      ? whenLiteralText(value)
      : '';
  const writeLiteral = (text: string) => {
    onChange({
      ...field,
      visibleIf: {
        ...condition,
        literal: controller ? (whenLiteral(controller, text) ?? text) : text,
      },
    });
  };
  return (
    <label className="flex flex-col gap-1 text-xs">
      {t('canvasWhenValue')}
      {choices ? (
        <select
          className="h-8 min-w-0 rounded-md border border-input bg-background px-2 text-xs"
          disabled={readOnly}
          value={literal}
          onChange={(event) => {
            writeLiteral(event.target.value);
          }}
        >
          {!choices.includes(literal) ? <option value={literal}>{literal || '—'}</option> : null}
          {choices.map((choice, index) => (
            <option key={choice} value={choice}>
              {labels?.[index] ?? choice}
            </option>
          ))}
        </select>
      ) : (
        <Input
          disabled={readOnly}
          value={literal}
          inputMode={
            controller?.schema?.type === 'number' || controller?.schema?.type === 'integer'
              ? 'decimal'
              : undefined
          }
          aria-invalid={!formComparison(field.visibleIf, draftComparisonFields(draft))}
          onChange={(event) => {
            writeLiteral(event.target.value);
          }}
        />
      )}
    </label>
  );
}

function VisibilityControl({
  draft,
  field,
  readOnly,
  onChange,
}: Readonly<DefaultValueProps & { draft: FormDraft }>) {
  const t = useText();
  const condition = schemaObject(field.visibleIf);
  const conditionField = typeof condition?.field === 'string' ? condition.field : '';
  const conditionOperator = typeof condition?.operator === 'string' ? condition.operator : '';
  const controllers = visibilityControllers(draft, field);
  const controller = draftComparisonFields(draft).find((entry) => entry.name === condition?.field);
  const operators = controller ? whenOperators(controller) : [];
  const selectClass = 'h-8 min-w-0 rounded-md border border-input bg-background px-2 text-xs';
  return (
    <div className="flex flex-wrap gap-2">
      <label className="flex flex-col gap-1 text-xs">
        {t('formFieldVisibility')}
        <select
          className={selectClass}
          disabled={readOnly}
          value={field.visibleIf === undefined ? 'always' : 'when'}
          onChange={(event) => {
            const first = controllers[0];
            onChange({
              ...field,
              visibleIf: event.target.value === 'always' ? undefined : initialVisibility(first),
            });
          }}
        >
          <option value="always">{t('formVisibilityAlways')}</option>
          <option value="when">{t('formVisibilityWhen')}</option>
        </select>
      </label>
      {field.visibleIf !== undefined ? (
        <>
          <label className="flex flex-col gap-1 text-xs">
            {t('canvasWhenField')}
            <select
              className={selectClass}
              disabled={readOnly}
              value={conditionField}
              onChange={(event) => {
                const next = controllers.find((entry) => entry.name === event.target.value);
                if (next)
                  onChange({
                    ...field,
                    visibleIf: initialVisibility(next),
                  });
              }}
            >
              {!controllers.some((entry) => entry.name === condition?.field) ? (
                <option value={conditionField}>{conditionField || '—'}</option>
              ) : null}
              {controllers.map((entry) => (
                <option key={entry.name} value={entry.name}>
                  {entry.name}
                </option>
              ))}
            </select>
          </label>
          <label className="flex flex-col gap-1 text-xs">
            {t('canvasWhenOperator')}
            <select
              className={selectClass}
              disabled={readOnly}
              value={conditionOperator}
              onChange={(event) => {
                onChange({
                  ...field,
                  visibleIf: { ...condition, operator: event.target.value as WhenOperator },
                });
              }}
            >
              {!operators.includes(condition?.operator as WhenOperator) ? (
                <option value={conditionOperator}>{conditionOperator || '—'}</option>
              ) : null}
              {operators.map((operator) => (
                <option key={operator}>{operator}</option>
              ))}
            </select>
          </label>
          <VisibilityLiteralControl
            draft={draft}
            field={field}
            readOnly={readOnly}
            onChange={onChange}
            controller={controller}
          />
        </>
      ) : null}
    </div>
  );
}

function FieldEditor({
  draft,
  field,
  index,
  readOnly,
  onChange,
  onRemove,
  onMove,
  count,
  allowSecret,
}: Readonly<{
  field: FormFieldDraft;
  draft: FormDraft;
  index: number;
  readOnly: boolean;
  onChange: (field: FormFieldDraft) => void;
  onRemove: () => void;
  onMove: (direction: -1 | 1) => void;
  count: number;
  allowSecret: boolean;
}>) {
  const t = useText();
  const label =
    field.title.trim() || field.name.trim() || t('formFieldUntitled', { index: index + 1 });
  const [open, setOpen] = useState(() => !field.name || !field.title);
  const kind = FIELD_KINDS.find((entry) => entry.value === field.kind);
  return (
    <div className="space-y-3 rounded-md border border-border p-3">
      <div className="flex items-center gap-2">
        <button
          type="button"
          className="flex min-w-0 flex-1 items-center gap-2 text-left text-xs text-foreground"
          aria-expanded={open}
          aria-label={t('formFieldEdit', { name: label })}
          onClick={() => {
            setOpen((value) => !value);
          }}
        >
          <ChevronDown
            className={`size-3.5 shrink-0 motion-safe:transition-transform ${open ? '' : '-rotate-90'}`}
            aria-hidden="true"
          />
          <span className="min-w-0 flex-1 truncate font-medium">{label}</span>
          {kind ? <span className="shrink-0 text-muted-foreground">{t(kind.labelKey)}</span> : null}
        </button>
        {!readOnly ? (
          <>
            <Button
              type="button"
              variant="ghost"
              size="icon"
              disabled={index === 0}
              aria-label={t('formFieldMoveUp', { name: label })}
              onClick={() => {
                onMove(-1);
              }}
            >
              <ArrowUp className="size-4" />
            </Button>
            <Button
              type="button"
              variant="ghost"
              size="icon"
              disabled={index + 1 === count}
              aria-label={t('formFieldMoveDown', { name: label })}
              onClick={() => {
                onMove(1);
              }}
            >
              <ArrowDown className="size-4" />
            </Button>
            <Button
              type="button"
              variant="ghost"
              size="icon"
              className="size-7 shrink-0 text-muted-foreground hover:text-danger"
              aria-label={t('formFieldRemove', { name: label })}
              title={t('formFieldRemove', { name: label })}
              onClick={onRemove}
            >
              <Trash2 className="size-3.5" aria-hidden="true" />
            </Button>
          </>
        ) : null}
      </div>

      {field.visibleIf !== undefined && !formState(formSchemaFromDraft(draft), {}).valid ? (
        <p role="alert" className="text-xs text-danger">
          {t('formProblemVisibility')}
        </p>
      ) : null}
      {open ? (
        <div className="space-y-3">
          <div className="grid gap-3 sm:grid-cols-2">
            <label className="block">
              <span className={labelClass}>{t('formFieldName')}</span>
              <Input
                className="mt-1 w-full font-mono text-sm"
                maxLength={FIELD_NAME_MAX}
                disabled={readOnly}
                value={field.name}
                onChange={(event) => {
                  onChange({ ...field, name: event.target.value });
                }}
              />
            </label>
            <label className="block">
              <span className={labelClass}>{t('formFieldTitle')}</span>
              <Input
                className="mt-1 w-full text-sm"
                maxLength={FIELD_TITLE_MAX}
                disabled={readOnly}
                value={field.title}
                onChange={(event) => {
                  onChange({ ...field, title: event.target.value });
                }}
              />
            </label>
            <label className="block">
              <span className={labelClass}>{t('formFieldKind')}</span>
              <Select
                value={field.kind}
                disabled={readOnly}
                onValueChange={(value) => {
                  onChange(changeFieldKind(field, value as FormFieldKind));
                }}
              >
                <SelectTrigger aria-label={t('formFieldKind')} className="mt-1 w-full">
                  <SelectValue />
                </SelectTrigger>
                <SelectContent>
                  {FIELD_KINDS.filter((kind) => allowSecret || kind.value !== 'secret').map(
                    (kind) => (
                      <SelectItem key={kind.value} value={kind.value}>
                        {t(kind.labelKey)}
                      </SelectItem>
                    ),
                  )}
                </SelectContent>
              </Select>
            </label>
            <label className="mt-4 flex items-center gap-2 text-xs text-foreground">
              <Checkbox
                aria-label={t('formFieldRequired')}
                checked={field.required}
                disabled={readOnly}
                onCheckedChange={(next) => {
                  onChange({ ...field, required: next === true });
                }}
              />
              {t('formFieldRequired')}
            </label>
          </div>

          <label className="block">
            <span className={labelClass}>{t('formFieldDescription')}</span>
            <Textarea
              className="mt-1 w-full text-sm"
              maxLength={DESCRIPTION_MAX}
              disabled={readOnly}
              value={field.description}
              onChange={(event) => {
                onChange({ ...field, description: event.target.value });
              }}
            />
          </label>

          {field.kind === 'select' || field.kind === 'list' ? (
            <div className="flex flex-col gap-2">
              <label className="block">
                <span className={labelClass}>{t('formFieldOptions')}</span>
                <Textarea
                  className="mt-1 w-full font-mono text-xs"
                  disabled={readOnly}
                  value={field.options}
                  onChange={(event) => {
                    onChange({ ...field, options: event.target.value });
                  }}
                />
              </label>
              <label className="flex flex-col gap-1">
                <span className={labelClass}>{t('formFieldOptionLabels')}</span>
                <Textarea
                  disabled={readOnly}
                  value={field.optionLabels}
                  onChange={(event) => {
                    onChange({ ...field, optionLabels: event.target.value });
                  }}
                />
              </label>
              {!readOnly ? <ResourceChoicePicker field={field} onChange={onChange} /> : null}
            </div>
          ) : null}

          {field.kind === 'list' ? (
            <div className="grid gap-2 sm:grid-cols-2">
              {(['minItems', 'maxItems'] as const).map((key) => (
                <label key={key} className="flex flex-col gap-1">
                  <span className={labelClass}>
                    {t(key === 'minItems' ? 'formFieldMinItems' : 'formFieldMaxItems')}
                  </span>
                  <Input
                    type="number"
                    min={0}
                    max={100}
                    step={1}
                    disabled={readOnly}
                    value={field[key]}
                    onChange={(event) => {
                      onChange({ ...field, [key]: event.target.value });
                    }}
                  />
                </label>
              ))}
            </div>
          ) : null}

          {field.kind !== 'secret' ? (
            <DefaultValueControl field={field} readOnly={readOnly} onChange={onChange} />
          ) : null}
          <VisibilityControl draft={draft} field={field} readOnly={readOnly} onChange={onChange} />
        </div>
      ) : null}
    </div>
  );
}

export function FormEditor({
  draft,
  onChange,
  readOnly = false,
  allowSecret = true,
}: Readonly<{
  draft: FormDraft;
  onChange: (draft: FormDraft) => void;
  readOnly?: boolean;
  allowSecret?: boolean;
}>) {
  const t = useText();
  const atLimit = draft.fields.length >= FORM_FIELD_LIMIT;
  return (
    <div className="space-y-4">
      <label className="block">
        <span className={labelClass}>{t('formsTitleLabel')}</span>
        <Input
          className="mt-1 w-full text-sm"
          maxLength={FIELD_TITLE_MAX}
          disabled={readOnly}
          value={draft.title}
          onChange={(event) => {
            onChange({ ...draft, title: event.target.value });
          }}
        />
      </label>
      <label className="block">
        <span className={labelClass}>{t('formFieldDescription')}</span>
        <Textarea
          className="mt-1 w-full text-sm"
          maxLength={DESCRIPTION_MAX}
          disabled={readOnly}
          value={draft.description}
          onChange={(event) => {
            onChange({ ...draft, description: event.target.value });
          }}
        />
      </label>

      <div className="space-y-3">
        {draft.fields.map((field, index) => (
          <FieldEditor
            key={field.uiKey}
            field={field}
            draft={draft}
            index={index}
            count={draft.fields.length}
            allowSecret={allowSecret}
            onMove={(direction) => {
              const fields = [...draft.fields];
              const target = index + direction;
              if (target < 0 || target >= fields.length) return;
              const current = fields[index];
              const adjacent = fields[target];
              if (!current || !adjacent) return;
              [fields[index], fields[target]] = [adjacent, current];
              onChange({ ...draft, fields });
            }}
            readOnly={readOnly}
            onChange={(next) => {
              onChange(updateFormField(draft, field, next));
            }}
            onRemove={() => {
              onChange({
                ...draft,
                fields: draft.fields.filter((item) => item.uiKey !== field.uiKey),
              });
            }}
          />
        ))}
      </div>

      {!readOnly ? (
        <div className="flex flex-wrap items-center gap-3">
          <Button
            type="button"
            variant="outline"
            size="sm"
            disabled={atLimit}
            onClick={() => {
              onChange({ ...draft, fields: [...draft.fields, newFormField()] });
            }}
          >
            <Plus className="size-3.5" aria-hidden="true" /> {t('formFieldAdd')}
          </Button>
          {atLimit ? (
            <p className="text-xs text-muted-foreground">
              {t('formFieldLimit', { limit: FORM_FIELD_LIMIT })}
            </p>
          ) : null}
        </div>
      ) : null}
    </div>
  );
}
