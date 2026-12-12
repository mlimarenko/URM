"""Bounded ADWS codec: framing, lengths and fail-closed decoding."""

from __future__ import annotations

import struct
import xml.etree.ElementTree as ET

import pytest
from urm_directory_ldap.adws_codec import (
    CodecError,
    Element,
    Limits,
    Preamble,
    decode_document,
    decode_envelope,
    encode_document,
    encode_envelope,
    end_message,
    int31_decode,
    int31_encode,
    upgrade_response,
)


@pytest.mark.parametrize(
    ("value", "encoded"),
    [
        (0, b"\x00"),
        (1, b"\x01"),
        (127, b"\x7f"),
        (128, b"\x80\x01"),
        (145, b"\x91\x01"),
        (255, b"\xff\x01"),
        (500, b"\xf4\x03"),
        (5521, b"\x91\x2b"),
        (16383, b"\xff\x7f"),
        (16384, b"\x80\x80\x01"),
        (0x7FFFFFFF, b"\xff\xff\xff\xff\x07"),
    ],
)
def test_int31_matches_mc_nbfx_examples(value: int, encoded: bytes) -> None:
    assert int31_encode(value) == encoded
    assert int31_decode(encoded) == (value, len(encoded))


@pytest.mark.parametrize("value", [-1, 0x80000000, True, 1.0])
def test_int31_rejects_out_of_range(value: object) -> None:
    with pytest.raises(CodecError):
        int31_encode(value)  # type: ignore[arg-type]


def test_int31_rejects_truncated_and_overlong() -> None:
    with pytest.raises(CodecError):
        int31_decode(b"\x80")
    with pytest.raises(CodecError):
        int31_decode(b"\xff\xff\xff\xff\xff\x01")


def _sample_tree() -> Element:
    return Element(
        "Envelope",
        prefix="s",
        attributes=(("xmlns", "s", "http://www.w3.org/2003/05/soap-envelope"),),
        children=(
            Element(
                "Header",
                prefix="s",
                children=(
                    Element(
                        "Action",
                        prefix="wsa",
                        attributes=(("xmlns", "wsa", "http://www.w3.org/2005/08/addressing"),),
                        children=("http://schemas.xmlsoap.org/ws/2004/09/transfer/Create",),
                    ),
                ),
            ),
            Element("Body", prefix="s"),
        ),
    )


def test_document_roundtrip_is_balanced_xml() -> None:
    payload = encode_document(_sample_tree())
    assert payload[0] == 0x00  # empty StringTable
    xml, strings = decode_document(payload)
    assert strings == ()
    root = ET.fromstring(xml)
    assert root.tag == "{http://www.w3.org/2003/05/soap-envelope}Envelope"
    action = root.find(".//{http://www.w3.org/2005/08/addressing}Action")
    assert action is not None
    assert action.text == "http://schemas.xmlsoap.org/ws/2004/09/transfer/Create"


def test_document_escapes_text_and_attributes() -> None:
    tree = Element(
        "v",
        attributes=(
            ("xmlns", "xsi", "http://www.w3.org/2001/XMLSchema-instance"),
            ("xsi", "type", "a<b"),
        ),
        children=('x&y<z>"',),
    )
    payload = encode_document(tree)
    xml, _ = decode_document(payload)
    root = ET.fromstring(xml)
    assert root.text == 'x&y<z>"'


def test_session_dictionary_is_per_message() -> None:
    # StringTable with one string "urn:uuid:test"; element record 0x44 ('a' prefix,
    # dictionary id 1) must resolve from this message only.
    table = int31_encode(13) + b"urn:uuid:test"
    document = b"\x44\x01" + b"\x98\x04body" + b"\x01"
    xml, strings = decode_document(int31_encode(len(table)) + table + document)
    assert strings == ("urn:uuid:test",)
    assert "a:urn:uuid:test" in xml


def test_unknown_dictionary_id_fails_closed() -> None:
    document = b"\x44\x01" + b"\x01"
    payload = int31_encode(0) + document
    with pytest.raises(CodecError):
        decode_document(payload)


def test_unknown_and_unsupported_records_fail_closed() -> None:
    comment_record = int31_encode(0) + b"\x02\x04test"  # CommentRecord
    array_record = int31_encode(0) + b"\x40\x01a\x01\x03"  # ArrayRecord
    with pytest.raises(CodecError):
        decode_document(comment_record)
    with pytest.raises(CodecError):
        decode_document(array_record)


def test_truncated_document_and_text_fail_closed() -> None:
    payload = encode_document(_sample_tree())
    shortened = payload[:-6]
    truncated_text = int31_encode(0) + b"\x40\x01a\x98\x05ab"
    with pytest.raises(CodecError):
        decode_document(shortened)
    with pytest.raises(CodecError):
        decode_document(truncated_text)


def test_record_and_depth_limits_fail_closed() -> None:
    deep = Element("a")
    node = deep
    for _ in range(8):
        child = Element("a")
        object.__setattr__(node, "children", (child,))
        node = child
    payload = encode_document(deep)
    depth_limits = Limits(max_depth=4)
    record_limits = Limits(max_records=3)
    with pytest.raises(CodecError):
        decode_document(payload, limits=depth_limits)
    with pytest.raises(CodecError):
        decode_document(payload, limits=record_limits)


def test_preamble_and_control_records_match_native_shape() -> None:
    preamble = Preamble(
        "net.tcp://dc1.example.test:9389/ActiveDirectoryWebServices/Windows/ResourceFactory"
    ).encode()
    assert preamble.startswith(b"\x00\x01\x00\x01\x02\x02")
    assert preamble.endswith(b"application/negotiate\x09") is False
    assert b"\x09" in preamble
    assert upgrade_response(b"\x0a")
    assert not upgrade_response(b"\x0b")
    assert end_message() == b"\x0c"


def test_envelope_roundtrip_and_length_guard() -> None:
    document = encode_document(_sample_tree())
    frame = encode_envelope(document)
    assert frame.startswith(b"\x06")
    assert decode_envelope(frame) == document
    with pytest.raises(CodecError):
        decode_envelope(frame[:-1])
    with pytest.raises(CodecError):
        decode_envelope(b"\x0c")
    message_limits = Limits(max_message_bytes=8)
    with pytest.raises(CodecError):
        decode_envelope(frame, limits=message_limits)
    oversized = b"\x00" * 32
    with pytest.raises(CodecError):
        encode_envelope(oversized, limits=message_limits)


def test_chars16_and_unicode_text_records_decode() -> None:
    text16 = "x" * 300
    payload = (
        int31_encode(0) + b"\x40\x01a" + b"\x9a" + struct.pack("<H", len(text16)) + text16.encode()
    )
    payload += b"\x01"
    xml, _ = decode_document(payload)
    assert text16 in xml
    unicode_payload = (
        int31_encode(0) + b"\x40\x01a" + b"\xb6\x04" + "ab".encode("utf-16-le") + b"\x01"
    )
    xml, _ = decode_document(unicode_payload)
    assert "ab" in xml


@pytest.mark.parametrize(
    ("record", "expected"),
    [
        (b"\xa8", ""),
        (b"\xaa\x02", "Envelope"),
        (b"\xaa\x01", "local"),
        (b"\xbc\x19\x01", "z:local"),
        (b"\x9e\x02\x00\xff", "AP8="),
        (b"\xac" + bytes(16), "urn:uuid:00000000-0000-0000-0000-000000000000"),
    ],
)
@pytest.mark.parametrize("with_end", [False, True])
def test_nbfx_text_records(record: bytes, expected: str, with_end: bool) -> None:
    table = b"\x05local"
    text = bytes([record[0] + int(with_end)]) + record[1:]
    payload = bytes([len(table)]) + table + b"\x40\x01a" + text
    if not with_end:
        payload += b"\x01"
    xml, _ = decode_document(payload)
    assert xml == f"<a>{expected}</a>"


def test_dictionary_text_and_qname_in_attributes() -> None:
    table = b"\x05local"
    payload = bytes([len(table)]) + table + b"\x40\x01a\x04\x01b\xbc\x00\x01\xaa\x02\x01"
    xml, _ = decode_document(payload)
    assert xml == '<a b="a:local">Envelope</a>'


@pytest.mark.parametrize(
    "text",
    [
        b"\xaa\x01",
        b"\xbc\x1a\x00",
        b"\xbc\x00\x01",
        b"\xbc\x00",
        b"\x9e\x02x",
        b"\xb4\x02",
        b"\x90",
        b"\x98\x01\xff",
    ],
)
def test_invalid_or_unsupported_text_fails_closed(text: bytes) -> None:
    with pytest.raises(CodecError):
        decode_document(b"\x00\x40\x01a" + text + b"\x01")


def test_attribute_with_end_element_text_is_invalid() -> None:
    with pytest.raises(CodecError):
        decode_document(b"\x00\x40\x01a\x04\x01b\xa9\x01")


def test_text_with_end_closes_only_current_element() -> None:
    xml, _ = decode_document(b"\x00\x40\x01a\x40\x01b\x99\x01x\x01")
    assert xml == "<a><b>x</b></a>"


def test_chars8_with_end_in_envelope_header_preserves_siblings() -> None:
    # Synthetic NBFX, not a retained native response; the string table is empty.
    payload = (
        b"\x00\x40\x08Envelope\x40\x06Header"
        b"\x40\x06Action\x99\x03one"
        b"\x40\x09RelatesTo\x99\x03two"
        b"\x01\x40\x04Body\x01\x01"
    )
    xml, strings = decode_document(payload)
    assert strings == ()
    assert xml == (
        "<Envelope><Header><Action>one</Action><RelatesTo>two</RelatesTo>"
        "</Header><Body></Body></Envelope>"
    )


@pytest.mark.parametrize("text", [b"\x99", b"\x99\x03ab"])
def test_chars8_with_end_truncation_fails_closed(text: bytes) -> None:
    with pytest.raises(CodecError):
        decode_document(b"\x00\x40\x01a" + text)


def test_chars8_with_end_in_attribute_fails_closed() -> None:
    with pytest.raises(CodecError, match="end-element text in attribute"):
        decode_document(b"\x00\x40\x01a\x04\x01b\x99\x01x\x01")


@pytest.mark.parametrize(
    ("record", "value", "expected"),
    [
        (0x98, b"\x01x", "x"),
        (0x9A, b"\x01\x00x", "x"),
        (0x9C, b"\x01\x00\x00\x00x", "x"),
        (0x9E, b"\x01\xff", "/w=="),
        (0xA0, b"\x01\x00\xff", "/w=="),
        (0xA2, b"\x01\x00\x00\x00\xff", "/w=="),
        (0xA8, b"", ""),
        (0xAA, b"\x01", "local"),
        (0xAC, bytes(16), "urn:uuid:00000000-0000-0000-0000-000000000000"),
        (0xB0, bytes(16), "00000000-0000-0000-0000-000000000000"),
        (0xB2, b"\x01" + bytes(7), "1"),
        (0xB4, b"\x01", "true"),
        (0xBC, b"\x00\x01", "a:local"),
        (0xB6, b"\x02x\x00", "x"),
        (0xB8, b"\x02\x00x\x00", "x"),
        (0xBA, b"\x02\x00\x00\x00x\x00", "x"),
    ],
)
def test_text_record_base_and_implicit_end_are_equivalent(
    record: int, value: bytes, expected: str
) -> None:
    table_and_root = b"\x06\x05local\x40\x01a"
    explicit, _ = decode_document(table_and_root + bytes([record]) + value + b"\x01")
    implicit, _ = decode_document(table_and_root + bytes([record + 1]) + value)
    assert (ET.fromstring(explicit).text or "") == expected
    assert ET.fromstring(implicit).text == ET.fromstring(explicit).text


@pytest.mark.parametrize("record", [0x99, 0x9B, 0x9D, 0x9F, 0xA1, 0xA3, 0xA9, 0xAB, 0xBD])
def test_implicit_end_records_are_rejected_in_attributes(record: int) -> None:
    with pytest.raises(CodecError, match="end-element text in attribute"):
        decode_document(b"\x00\x40\x01a\x04\x01b" + bytes([record]))


@pytest.mark.parametrize("text", [b"\x9a\x01", b"\x9c\x01\x00", b"\xa0\x01", b"\xa2\x01\x00"])
def test_truncated_text_length_width_fails_closed(text: bytes) -> None:
    with pytest.raises(CodecError):
        decode_document(b"\x00\x40\x01a" + text)


def test_neighboring_unsupported_text_fails_closed() -> None:
    with pytest.raises(CodecError, match="unsupported text record"):
        decode_document(b"\x00\x40\x01a\xa4\x01")


def test_binary_text_length_is_bounded() -> None:
    string_limits = Limits(max_string_bytes=4)
    with pytest.raises(CodecError):
        decode_document(b"\x00\x40\x01a\x9e\x05abcde\x01", limits=string_limits)
