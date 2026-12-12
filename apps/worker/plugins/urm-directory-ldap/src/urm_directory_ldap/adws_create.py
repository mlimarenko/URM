"""ADWS Create: one Add-owned identity for user, group and OU.

The request is WS-Transfer ``Create`` with an MS-WSTIM ``AddRequest`` on the
``ResourceFactory`` endpoint. Only a ``CreateResponse`` whose ``RelatesTo``
matches this message and whose ``wxf:ResourceCreated`` carries an
``ad:objectReferenceProperty`` in GUID form is accepted as Add-owned identity
(MS-ADDM 2.3.1: the GUID form MUST equal ``O!objectGUID``). A DN reference,
missing GUID, mismatched correlation or unparsable reply after dispatch stays
``effect_unknown`` and is never retried.
"""

from __future__ import annotations

from dataclasses import dataclass
from typing import Literal
from uuid import UUID, uuid4
from xml.etree import ElementTree

from urm_directory_ldap.adws_codec import CodecError, Element, encode_document
from urm_worker.plugins.resources import ResourceErrorCode

SOAP = "http://www.w3.org/2003/05/soap-envelope"
WSA = "http://www.w3.org/2005/08/addressing"
WXF = "http://schemas.xmlsoap.org/ws/2004/09/transfer"
AD = "http://schemas.microsoft.com/2008/1/ActiveDirectory"
ADATA = "http://schemas.microsoft.com/2008/1/ActiveDirectory/Data"
IMDA = "http://schemas.microsoft.com/2006/11/IdentityManagement/DirectoryAccess"
XSI = "http://www.w3.org/2001/XMLSchema-instance"
XSD = "http://www.w3.org/2001/XMLSchema"
_XSD_STRING = "xsd:string"

CREATE_ACTION = "http://schemas.xmlsoap.org/ws/2004/09/transfer/Create"
CREATE_RESPONSE_ACTION = "http://schemas.xmlsoap.org/ws/2004/09/transfer/CreateResponse"
ANONYMOUS = "http://www.w3.org/2005/08/addressing/anonymous"
DIALECT = "http://schemas.microsoft.com/2008/1/ActiveDirectory/Dialect/XPath-Level-1"
INSTANCE = "ldap:389"

ResourceType = Literal["user", "group", "ou"]


@dataclass(frozen=True)
class CreatedIdentity:
    guid: UUID
    message_id: str


class AdwsError(RuntimeError):
    """A stable failure with the stage and whether an effect was possible."""

    def __init__(self, code: ResourceErrorCode, *, stage: str, effect_possible: bool) -> None:
        self.code = code
        self.stage = stage
        self.effect_possible = effect_possible
        super().__init__(f"ADWS {stage} failed: {code}")


@dataclass(frozen=True)
class CreateRequest:
    message_id: str
    document: bytes


def _value(text: str, xsd_type: str = _XSD_STRING) -> Element:
    return Element(
        "value",
        prefix="ad",
        attributes=(("xsi", "type", xsd_type),),
        children=(text,),
    )


def _attribute(name: str, values: tuple[str, ...], xsd_type: str = _XSD_STRING) -> Element:
    return Element(
        "AttributeTypeAndValue",
        prefix="imda",
        children=(
            Element("AttributeType", prefix="imda", children=(name,)),
            Element(
                "AttributeValue",
                prefix="imda",
                children=tuple(_value(item, xsd_type) for item in values),
            ),
        ),
    )


def _identity_attributes(
    resource_type: ResourceType,
    name: str,
    parent_reference: str,
    attributes: dict[str, tuple[str, ...]],
    attribute_types: dict[str, str],
) -> tuple[Element, ...]:
    if resource_type == "ou":
        values: list[Element] = [
            _attribute("addata:objectClass", ("organizationalUnit",)),
            _attribute("ad:container-hierarchy-parent", (parent_reference,)),
            _attribute("ad:relativeDistinguishedName", (f"OU={name}",)),
            _attribute("addata:ou", (name,)),
        ]
    else:
        values = [
            _attribute("addata:objectClass", (resource_type,)),
            _attribute("ad:container-hierarchy-parent", (parent_reference,)),
            _attribute("ad:relativeDistinguishedName", (f"CN={name}",)),
            _attribute("addata:cn", (name,)),
        ]
    for key in sorted(attributes):
        values.append(
            _attribute(
                f"addata:{key}",
                attributes[key],
                attribute_types.get(key, _XSD_STRING),
            )
        )
    return tuple(values)


def build_create(  # noqa: PLR0913 - explicit Add identity inputs
    resource_type: ResourceType,
    *,
    name: str,
    parent_reference: str,
    resource_factory: str,
    attributes: dict[str, tuple[str, ...]] | None = None,
    attribute_types: dict[str, str] | None = None,
    message_id: str | None = None,
) -> CreateRequest:
    """Build one Create envelope; ``parent_reference`` is DN or GUID form."""
    if not name or not parent_reference:
        raise AdwsError("invalid_request", stage="request", effect_possible=False)
    message = message_id or f"urn:uuid:{uuid4()}"
    body = Element(
        "Body",
        prefix="s",
        children=(
            Element(
                "AddRequest",
                prefix="imda",
                attributes=((None, "Dialect", DIALECT),),
                children=_identity_attributes(
                    resource_type,
                    name,
                    parent_reference,
                    attributes or {},
                    attribute_types or {},
                ),
            ),
        ),
    )
    envelope = Element(
        "Envelope",
        prefix="s",
        attributes=(
            ("xmlns", "s", SOAP),
            ("xmlns", "wsa", WSA),
            ("xmlns", "wxf", WXF),
            ("xmlns", "ad", AD),
            ("xmlns", "addata", ADATA),
            ("xmlns", "imda", IMDA),
            ("xmlns", "xsi", XSI),
            ("xmlns", "xsd", XSD),
        ),
        children=(
            Element(
                "Header",
                prefix="s",
                children=(
                    Element(
                        "Action",
                        prefix="wsa",
                        attributes=(("s", "mustUnderstand", "1"),),
                        children=(CREATE_ACTION,),
                    ),
                    Element(
                        "IdentityManagementOperation",
                        prefix="imda",
                        attributes=(("s", "mustUnderstand", "1"),),
                    ),
                    Element("MessageID", prefix="wsa", children=(message,)),
                    Element(
                        "ReplyTo",
                        prefix="wsa",
                        children=(Element("Address", prefix="wsa", children=(ANONYMOUS,)),),
                    ),
                    Element(
                        "To",
                        prefix="wsa",
                        attributes=(("s", "mustUnderstand", "1"),),
                        children=(resource_factory,),
                    ),
                    Element("instance", prefix="ad", children=(INSTANCE,)),
                ),
            ),
            body,
        ),
    )
    try:
        document = encode_document(envelope)
    except CodecError:
        raise AdwsError("invalid_request", stage="request", effect_possible=False) from None
    return CreateRequest(message_id=message, document=document)


def _local(tag: str) -> tuple[str, str]:
    if tag.startswith("{"):
        namespace, _, local = tag[1:].partition("}")
        return namespace, local
    return "", tag


def _child(element: ElementTree.Element, namespace: str, name: str) -> ElementTree.Element | None:
    for item in element:
        if _local(item.tag) == (namespace, name):
            return item
    return None


def _only(
    element: ElementTree.Element, namespace: str, name: str, *, effect_possible: bool
) -> ElementTree.Element:
    matches = [item for item in element if _local(item.tag) == (namespace, name)]
    if len(matches) != 1:
        raise AdwsError(
            "effect_unknown" if effect_possible else "invalid_provider_response",
            stage="identity",
            effect_possible=effect_possible,
        )
    return matches[0]


def _fault_code(xml: ElementTree.Element) -> ResourceErrorCode:
    text = "".join(xml.itertext()).lower()
    if "alreadyexists" in text or "already exists" in text or "entryalreadyexists" in text:
        return "conflict"
    if "insufficientaccessrights" in text or "accessdenied" in text or "access denied" in text:
        return "permission_denied"
    if "unwillingto" in text or "notsupported" in text or "not supported" in text:
        return "unsupported"
    return "invalid_request"


def _unproven(effect_possible: bool, stage: str) -> AdwsError:
    """A reply that does not prove this Create's outcome either way."""
    return AdwsError(
        "effect_unknown" if effect_possible else "invalid_provider_response",
        stage=stage,
        effect_possible=effect_possible,
    )


def _identity_error() -> AdwsError:
    """The reply was addressed to this message but carries no Add-owned identity."""
    return AdwsError("effect_unknown", stage="identity", effect_possible=True)


def _parse_envelope(payload: str, effect_possible: bool) -> ElementTree.Element:
    try:
        xml = ElementTree.fromstring(payload)
    except ElementTree.ParseError:
        raise _unproven(effect_possible, "protocol") from None
    if _local(xml.tag) != (SOAP, "Envelope"):
        raise _unproven(effect_possible, "protocol")
    return xml


def _check_correlation(header: ElementTree.Element, expected_message_id: str) -> None:
    action = _only(header, WSA, "Action", effect_possible=True)
    if (action.text or "") != CREATE_RESPONSE_ACTION:
        raise _identity_error()
    relates = _only(header, WSA, "RelatesTo", effect_possible=True)
    if (relates.text or "").strip().lower() != expected_message_id.lower():
        raise _identity_error()


def parse_create_response(
    payload: str,
    *,
    expected_message_id: str,
    effect_possible: bool,
) -> CreatedIdentity:
    """Accept only this message's CreateResponse with a GUID resource reference."""
    xml = _parse_envelope(payload, effect_possible)
    header = _child(xml, SOAP, "Header")
    body = _child(xml, SOAP, "Body")
    if body is None:
        raise _unproven(effect_possible, "protocol")
    fault = _child(body, SOAP, "Fault")
    if fault is not None:
        raise AdwsError(_fault_code(fault), stage="server", effect_possible=effect_possible)
    if header is None:
        raise _identity_error()
    _check_correlation(header, expected_message_id)
    created = _only(body, WXF, "ResourceCreated", effect_possible=True)
    reference = _only(created, WSA, "ReferenceParameters", effect_possible=True)
    property_element = _only(reference, AD, "objectReferenceProperty", effect_possible=True)
    if property_element.text is None:
        raise _identity_error()
    try:
        guid = UUID(property_element.text.strip())
    except ValueError:
        # A DN or any other reference form is a locator, never Add-owned identity.
        raise _identity_error() from None
    if guid.int == 0:
        raise _identity_error()
    return CreatedIdentity(guid=guid, message_id=expected_message_id)
