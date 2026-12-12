"""ADWS Create request shape and Add-owned identity boundary."""

from __future__ import annotations

import xml.etree.ElementTree as ET
from uuid import UUID, uuid4

import pytest
from urm_directory_ldap.adws_codec import decode_document
from urm_directory_ldap.adws_create import (
    AD,
    CREATE_RESPONSE_ACTION,
    SOAP,
    WSA,
    WXF,
    AdwsError,
    build_create,
    parse_create_response,
)

NS = {
    "s": SOAP,
    "wsa": WSA,
    "wxf": WXF,
    "ad": AD,
    "imda": "http://schemas.microsoft.com/2006/11/IdentityManagement/DirectoryAccess",
    "addata": "http://schemas.microsoft.com/2008/1/ActiveDirectory/Data",
}
FACTORY = "net.tcp://dc1.example.test:9389/ActiveDirectoryWebServices/Windows/ResourceFactory"


def _pairs(element: ET.Element) -> dict[str, str | None]:
    pairs: dict[str, str | None] = {}
    for pair in element.findall("imda:AttributeTypeAndValue", NS):
        name_element = pair.find("imda:AttributeType", NS)
        value_element = pair.find("imda:AttributeValue/ad:value", NS)
        assert name_element is not None
        assert name_element.text is not None
        assert value_element is not None
        pairs[name_element.text] = value_element.text
    return pairs


def _request_xml(document: bytes) -> ET.Element:
    xml, _ = decode_document(document)
    return ET.fromstring(xml)


def _response(
    guid: str | None,
    *,
    message_id: str,
    action: str = CREATE_RESPONSE_ACTION,
    reference_name: str = "objectReferenceProperty",
) -> str:
    reference = f"<ad:{reference_name}>{guid}</ad:{reference_name}>" if guid is not None else ""
    return f"""<s:Envelope xmlns:s="{SOAP}" xmlns:wsa="{WSA}" xmlns:wxf="{WXF}" \
xmlns:ad="{AD}"><s:Header>
<wsa:Action>{action}</wsa:Action><wsa:RelatesTo>{message_id}</wsa:RelatesTo></s:Header>
<s:Body><wxf:ResourceCreated>
<wsa:Address>net.tcp://dc1.example.test:9389/ActiveDirectoryWebServices/Windows/Resource</wsa:Address>
<wsa:ReferenceParameters>{reference}</wsa:ReferenceParameters>
</wxf:ResourceCreated></s:Body></s:Envelope>"""


def test_create_request_carries_identity_attributes() -> None:
    request = build_create(
        "group",
        name="Team",
        parent_reference="OU=Groups,DC=example,DC=test",
        resource_factory=FACTORY,
        attributes={
            "sAMAccountName": ("team",),
            "groupType": ("-2147483646",),
            "description": ("team",),
        },
    )
    root = _request_xml(request.document)
    action = root.find("s:Header/wsa:Action", NS)
    assert action is not None
    assert action.text == "http://schemas.xmlsoap.org/ws/2004/09/transfer/Create"
    add = root.find("s:Body/imda:AddRequest", NS)
    assert add is not None
    pairs = _pairs(add)
    assert pairs["addata:objectClass"] == "group"
    assert pairs["ad:relativeDistinguishedName"] == "CN=Team"
    assert pairs["ad:container-hierarchy-parent"] == "OU=Groups,DC=example,DC=test"
    assert pairs["addata:sAMAccountName"] == "team"
    assert pairs["addata:groupType"] == "-2147483646"


def test_create_request_selects_imda_operation() -> None:
    request = build_create(
        "user", name="Example", parent_reference="DC=example,DC=test", resource_factory=FACTORY
    )
    header = _request_xml(request.document).find("s:Header", NS)
    assert header is not None
    operation = header.find("imda:IdentityManagementOperation", NS)
    assert operation is not None
    for item in (header.find("wsa:Action", NS), operation, header.find("wsa:To", NS)):
        assert item is not None
        assert item.get(f"{{{SOAP}}}mustUnderstand") == "1"
    assert header.findtext("wsa:To", namespaces=NS) == FACTORY
    assert header.findtext("ad:instance", namespaces=NS) == "ldap:389"


def test_create_request_for_ou_uses_ou_rdn() -> None:
    request = build_create(
        "ou",
        name="People",
        parent_reference="DC=example,DC=test",
        resource_factory=FACTORY,
    )
    add = _request_xml(request.document).find("s:Body/imda:AddRequest", NS)
    assert add is not None
    pairs = _pairs(add)
    assert pairs["ad:relativeDistinguishedName"] == "OU=People"
    assert pairs["addata:objectClass"] == "organizationalUnit"


def test_create_response_guid_is_the_only_identity() -> None:
    message = f"urn:uuid:{uuid4()}"
    guid = uuid4()
    created = parse_create_response(
        _response(str(guid), message_id=message), expected_message_id=message, effect_possible=True
    )
    assert created.guid == guid


@pytest.mark.parametrize(
    "body",
    [
        _response(None, message_id="urn:uuid:same"),
        _response("CN=Team,DC=example,DC=test", message_id="urn:uuid:same"),
        _response("not-a-guid", message_id="urn:uuid:same"),
        _response("00000000-0000-0000-0000-000000000000", message_id="urn:uuid:same"),
        _response(str(uuid4()), message_id="urn:uuid:same", reference_name="distinguishedName"),
        _response(
            str(uuid4()),
            message_id="urn:uuid:same",
            action="http://schemas.xmlsoap.org/ws/2004/09/transfer/GetResponse",
        ),
        _response(str(uuid4()), message_id="urn:uuid:other"),
        "<not-xml",
    ],
)
def test_non_guid_or_uncorrelated_response_is_unknown(body: str) -> None:
    with pytest.raises(AdwsError) as raised:
        parse_create_response(body, expected_message_id="urn:uuid:same", effect_possible=True)
    assert raised.value.code == "effect_unknown"
    assert raised.value.effect_possible


@pytest.mark.parametrize(
    "duplicate", ["Action", "RelatesTo", "ResourceCreated", "objectReferenceProperty"]
)
def test_duplicate_identity_levels_are_unknown(duplicate: str) -> None:
    message = "urn:uuid:same"
    guid = str(uuid4())
    body = _response(guid, message_id=message)
    if duplicate == "Action":
        body = body.replace("</wsa:Action>", "</wsa:Action><wsa:Action>dup</wsa:Action>")
    elif duplicate == "RelatesTo":
        body = body.replace(
            "</wsa:RelatesTo>", "</wsa:RelatesTo><wsa:RelatesTo>dup</wsa:RelatesTo>"
        )
    elif duplicate == "ResourceCreated":
        body = body.replace("</s:Body>", "<wxf:ResourceCreated/></s:Body>")
    else:
        body = body.replace(
            "</wsa:ReferenceParameters>",
            "<ad:objectReferenceProperty>dup</ad:objectReferenceProperty></wsa:ReferenceParameters>",
        )
    with pytest.raises(AdwsError) as raised:
        parse_create_response(body, expected_message_id=message, effect_possible=True)
    assert raised.value.code == "effect_unknown"


def test_fault_is_a_definite_refusal() -> None:
    fault = f"""<s:Envelope xmlns:s="{SOAP}"><s:Body><s:Fault>
<s:Code><s:Value>s:Receiver</s:Value></s:Code>
<s:Reason><s:Text>entryAlreadyExists</s:Text></s:Reason>
</s:Fault></s:Body></s:Envelope>"""
    with pytest.raises(AdwsError) as raised:
        parse_create_response(fault, expected_message_id="urn:uuid:same", effect_possible=True)
    assert raised.value.code == "conflict"


def test_dn_reference_is_never_adopted() -> None:
    body = _response("CN=Team,DC=example,DC=test", message_id="urn:uuid:same")
    with pytest.raises(AdwsError) as raised:
        parse_create_response(body, expected_message_id="urn:uuid:same", effect_possible=True)
    assert raised.value.code == "effect_unknown"


def test_build_rejects_blank_identity_inputs() -> None:
    with pytest.raises(AdwsError):
        build_create("ou", name="", parent_reference="DC=x", resource_factory=FACTORY)


def test_parent_reference_accepts_guid_form() -> None:
    guid = uuid4()
    request = build_create(
        "ou", name="People", parent_reference=str(guid), resource_factory=FACTORY
    )
    add = _request_xml(request.document).find("s:Body/imda:AddRequest", NS)
    assert add is not None
    pairs = _pairs(add)
    assert pairs["ad:container-hierarchy-parent"] == str(guid)
    parent = pairs["ad:container-hierarchy-parent"]
    assert parent is not None
    assert UUID(parent) == guid
