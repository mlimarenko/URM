# ruff: noqa: PLR0911, PLR2004 - NBFX record codes and one bounded decoder
"""Bounded MC-NMF / MC-NBFSE codec for the ADWS Create transport.

The framing follows the native ADWS evidence: MC-NMF preamble, upgrade to
MS-NNS with ``application/negotiate``, sized-envelope record ``0x06`` and the
MC-NBFSE body ``StringTable byte length + NBFS record stream``. ``MultiByteInt31``
is little-endian 7-bit groups (first group is least significant).

This module is the only codec owner. It never mutates a process-wide
dictionary, never falls back to a laxer decoder and fails closed on unknown
records. The static MC-NBFS dictionary is data copied from ``wcf`` 0.5.5
(BSD-3-Clause, see ``adws_static``); the code itself is this repository's
bounded implementation.
"""

from __future__ import annotations

import base64
import struct
from dataclasses import dataclass
from uuid import UUID

from urm_directory_ldap.adws_static import STATIC_DICTIONARY

_MAX_INT31 = 0x7FFFFFFF
_MAX_SHIFT = 28
_CHARS8_LIMIT = 0xFF
_CHARS16_LIMIT = 0xFFFF
_END_ELEMENT = 0x01
_SIZED_ENVELOPE = 0x06
_END_MESSAGE = 0x0C
_UPGRADE_RESPONSE = 0x0A


class CodecError(ValueError):
    """A malformed or unsupported frame; callers map it to a stable failure."""


def _decode_string(data: bytes, encoding: str) -> str:
    try:
        return data.decode(encoding)
    except UnicodeDecodeError as exc:
        raise CodecError("invalid encoded text") from exc


@dataclass(frozen=True)
class Limits:
    max_message_bytes: int = 1_048_576
    max_records: int = 20_000
    max_depth: int = 128
    max_string_bytes: int = 65_536


DEFAULT_LIMITS = Limits()


def int31_encode(value: int) -> bytes:
    """MC-NBFX MultiByteInt31: least-significant 7-bit group first."""
    if type(value) is not int or value < 0 or value > _MAX_INT31:
        raise CodecError("MultiByteInt31 out of range")
    out = bytearray()
    while True:
        group = value & 0x7F
        value >>= 7
        if value:
            out.append(group | 0x80)
        else:
            out.append(group)
            return bytes(out)


def int31_decode(data: bytes, offset: int = 0, *, limit: int = _MAX_INT31) -> tuple[int, int]:
    value = 0
    shift = 0
    while True:
        if offset >= len(data):
            raise CodecError("truncated MultiByteInt31")
        byte = data[offset]
        offset += 1
        value |= (byte & 0x7F) << shift
        if not byte & 0x80:
            if value > limit:
                raise CodecError("MultiByteInt31 exceeds bound")
            return value, offset
        shift += 7
        if shift > _MAX_SHIFT:
            raise CodecError("MultiByteInt31 is longer than 5 bytes")


@dataclass(frozen=True)
class Element:
    """One XML element for the literal-only encoder."""

    name: str
    prefix: str | None = None
    attributes: tuple[tuple[str | None, str, str], ...] = ()
    children: tuple[Element | str, ...] = ()


class DictionarySet:
    """Static MC-NBFS names plus one message's session strings (odd IDs)."""

    __slots__ = ("_session",)

    def __init__(self, session: tuple[str, ...] = ()) -> None:
        self._session = session

    def lookup(self, identifier: int) -> str:
        if identifier % 2:
            index = (identifier - 1) // 2
            if index >= len(self._session):
                raise CodecError("unknown session dictionary identifier")
            return self._session[index]
        try:
            return STATIC_DICTIONARY[identifier]
        except KeyError:
            raise CodecError("unknown static dictionary identifier") from None


def _write_string(value: str, limit: int) -> bytes:
    if not isinstance(value, str):
        raise CodecError("string expected")
    data = value.encode("utf-8")
    if len(data) > limit:
        raise CodecError("string exceeds bound")
    return int31_encode(len(data)) + data


def _write_text(value: str, limit: int) -> bytes:
    data = value.encode("utf-8")
    if len(data) > limit:
        raise CodecError("text exceeds bound")
    if len(data) <= _CHARS8_LIMIT:
        return bytes([0x98, len(data)]) + data
    if len(data) <= _CHARS16_LIMIT:
        return b"\x9a" + struct.pack("<H", len(data)) + data
    return b"\x9c" + struct.pack("<I", len(data)) + data


def _encode_element(element: Element, limit: int) -> bytes:
    out = bytearray()
    if element.prefix is None:
        out.append(0x40)
        out.extend(_write_string(element.name, limit))
    else:
        out.append(0x41)
        out.extend(_write_string(element.prefix, limit))
        out.extend(_write_string(element.name, limit))
    for prefix, name, value in element.attributes:
        if prefix is None:
            out.append(0x04)
            out.extend(_write_string(name, limit))
        elif prefix == "xmlns":
            out.append(0x09)
            out.extend(_write_string(name, limit))
            out.extend(_write_string(value, limit))
            continue
        else:
            out.append(0x05)
            out.extend(_write_string(prefix, limit))
            out.extend(_write_string(name, limit))
        out.extend(_write_text(value, limit))
    for child in element.children:
        if isinstance(child, str):
            out.extend(_write_text(child, limit))
        else:
            out.extend(_encode_element(child, limit))
    out.append(_END_ELEMENT)
    return bytes(out)


def encode_document(root: Element, *, limits: Limits = DEFAULT_LIMITS) -> bytes:
    """MC-NBFSE body: empty StringTable, then the literal NBFS record stream."""
    document = _encode_element(root, limits.max_string_bytes)
    if len(document) > limits.max_message_bytes:
        raise CodecError("document exceeds bound")
    return int31_encode(0) + document


class _Reader:
    __slots__ = ("data", "limits", "offset", "records")

    def __init__(self, data: bytes, limits: Limits) -> None:
        self.data = data
        self.offset = 0
        self.limits = limits
        self.records = 0

    def byte(self) -> int:
        if self.offset >= len(self.data):
            raise CodecError("truncated record")
        value = self.data[self.offset]
        self.offset += 1
        self.records += 1
        if self.records > self.limits.max_records:
            raise CodecError("record count exceeds bound")
        return value

    def take(self, size: int) -> bytes:
        if size < 0 or size > self.limits.max_string_bytes:
            raise CodecError("length exceeds bound")
        end = self.offset + size
        if end > len(self.data):
            raise CodecError("truncated value")
        value = self.data[self.offset : end]
        self.offset = end
        return value

    def int31(self) -> int:
        value, self.offset = int31_decode(
            self.data, self.offset, limit=self.limits.max_string_bytes
        )
        self.records += 1
        if self.records > self.limits.max_records:
            raise CodecError("record count exceeds bound")
        return value

    def string(self) -> str:
        return _decode_string(self.take(self.int31()), "utf-8")


def _lookup_attr(
    record: int, reader: _Reader, dictionaries: DictionarySet
) -> tuple[str | None, str, str]:
    if record == 0x04:
        name = reader.string()
        return None, name, _read_text(reader, dictionaries)
    if record == 0x05:
        prefix = reader.string()
        name = reader.string()
        return prefix, name, _read_text(reader, dictionaries)
    if record == 0x06:
        return None, dictionaries.lookup(reader.int31()), _read_text(reader, dictionaries)
    if record == 0x07:
        prefix = reader.string()
        return prefix, dictionaries.lookup(reader.int31()), _read_text(reader, dictionaries)
    if record == 0x08:
        return "xmlns", "", reader.string()
    if record == 0x09:
        name = reader.string()
        return "xmlns", name, reader.string()
    if record == 0x0A:
        return "xmlns", "", dictionaries.lookup(reader.int31())
    if record == 0x0B:
        prefix = reader.string()
        return "xmlns", prefix, dictionaries.lookup(reader.int31())
    if 0x0C <= record <= 0x25:
        prefix = chr(ord("a") + record - 0x0C)
        return prefix, dictionaries.lookup(reader.int31()), _read_text(reader, dictionaries)
    if 0x26 <= record <= 0x3F:
        prefix = chr(ord("a") + record - 0x26)
        name = reader.string()
        return prefix, name, _read_text(reader, dictionaries)
    raise CodecError("unknown attribute record")


def _element_name(
    record: int, reader: _Reader, dictionaries: DictionarySet
) -> tuple[str | None, str]:
    if record == 0x40:
        return None, reader.string()
    if record == 0x41:
        prefix = reader.string()
        return prefix, reader.string()
    if record == 0x42:
        return None, dictionaries.lookup(reader.int31())
    if record == 0x43:
        prefix = reader.string()
        return prefix, dictionaries.lookup(reader.int31())
    if 0x44 <= record <= 0x5D:
        return chr(ord("a") + record - 0x44), dictionaries.lookup(reader.int31())
    if 0x5E <= record <= 0x77:
        return chr(ord("a") + record - 0x5E), reader.string()
    raise CodecError("unknown element record")


_CONSTANT_TEXT = {0x80: "0", 0x82: "1", 0x84: "false", 0x86: "true", 0xA8: ""}
_PACKED_TEXT = {0x88: ("<b", 1), 0x8A: ("<h", 2), 0x8C: ("<i", 4), 0x8E: ("<q", 8), 0xB2: ("<Q", 8)}
_SIZED_BYTES = {0x9E: 1, 0xA0: 2, 0xA2: 4}
#: text record -> (length prefix width, encoding) for the sized string forms.
_SIZED_TEXT = {
    0x98: (1, "utf-8"),
    0x9A: (2, "utf-8"),
    0x9C: (4, "utf-8"),
    0xB6: (1, "utf-16-le"),
    0xB8: (2, "utf-16-le"),
    0xBA: (4, "utf-16-le"),
}


def _read_boolean_text(reader: _Reader) -> str:
    value = reader.take(1)
    if value not in {b"\x00", b"\x01"}:
        raise CodecError("invalid boolean text")
    return "true" if value == b"\x01" else "false"


def _read_qname_text(reader: _Reader, dictionaries: DictionarySet) -> str:
    prefix = reader.byte()
    if prefix > 25:
        raise CodecError("invalid QName prefix")
    return f"{chr(ord('a') + prefix)}:{dictionaries.lookup(reader.int31())}"


def _read_sized(reader: _Reader, width: int) -> bytes:
    return reader.take(int.from_bytes(reader.take(width), "little"))


def _read_text(reader: _Reader, dictionaries: DictionarySet, *, element: bool = False) -> str:
    record = reader.byte()
    if record & 1:
        if not element:
            raise CodecError("end-element text in attribute")
        record -= 1
    if record in _CONSTANT_TEXT:
        return _CONSTANT_TEXT[record]
    if record in _PACKED_TEXT:
        fmt, size = _PACKED_TEXT[record]
        return str(struct.unpack(fmt, reader.take(size))[0])
    if record == 0xB4:
        return _read_boolean_text(reader)
    if record == 0xAA:
        return dictionaries.lookup(reader.int31())
    if record == 0xBC:
        return _read_qname_text(reader, dictionaries)
    if record in _SIZED_BYTES:
        return base64.b64encode(_read_sized(reader, _SIZED_BYTES[record])).decode("ascii")
    if record in _SIZED_TEXT:
        width, encoding = _SIZED_TEXT[record]
        return _decode_string(_read_sized(reader, width), encoding)
    if record == 0xAC:
        return f"urn:uuid:{UUID(bytes_le=reader.take(16))}"
    if record == 0xB0:
        return str(UUID(bytes_le=reader.take(16)))
    raise CodecError("unsupported text record")


def _escape(value: str) -> str:
    return (
        value.replace("&", "&amp;").replace("<", "&lt;").replace(">", "&gt;").replace('"', "&quot;")
    )


class _Node:
    __slots__ = ("attributes", "children", "name", "prefix")

    def __init__(self, prefix: str | None, name: str) -> None:
        self.prefix = prefix
        self.name = name
        self.attributes: list[tuple[str | None, str, str]] = []
        self.children: list[_Node | str] = []


def _serialise(node: _Node) -> str:
    tag = f"{node.prefix}:{node.name}" if node.prefix else node.name
    parts = [f"<{tag}"]
    for prefix, name, value in node.attributes:
        if prefix == "xmlns":
            label = f"xmlns:{name}" if name else "xmlns"
        elif prefix:
            label = f"{prefix}:{name}"
        else:
            label = name
        parts.append(f' {label}="{_escape(value)}"')
    parts.append(">")
    for child in node.children:
        parts.append(_escape(child) if isinstance(child, str) else _serialise(child))
    parts.append(f"</{tag}>")
    return "".join(parts)


def _read_string_table(table: bytes, limits: Limits) -> list[str]:
    strings: list[str] = []
    position = 0
    while position < len(table):
        size, position = int31_decode(table, position, limit=limits.max_string_bytes)
        raw = table[position : position + size]
        if len(raw) != size:
            raise CodecError("truncated string table entry")
        position += size
        strings.append(_decode_string(raw, "utf-8"))
    return strings


def _has_attribute(reader: _Reader) -> bool:
    """Attribute records are ``0x04``..``0x3F``; anything else ends the element."""
    return reader.offset < len(reader.data) and 0x04 <= reader.data[reader.offset] <= 0x3F


def _read_open_element(record: int, reader: _Reader, dictionaries: DictionarySet) -> _Node:
    prefix, name = _element_name(record, reader, dictionaries)
    node = _Node(prefix, name)
    while _has_attribute(reader):
        following = reader.byte()
        node.attributes.append(_lookup_attr(following, reader, dictionaries))
    return node


def _attach_element(
    record: int,
    reader: _Reader,
    dictionaries: DictionarySet,
    stack: list[_Node],
    root: _Node | None,
) -> _Node:
    node = _read_open_element(record, reader, dictionaries)
    if stack:
        stack[-1].children.append(node)
    elif root is not None:
        raise CodecError("multiple root elements")
    stack.append(node)
    if len(stack) > reader.limits.max_depth:
        raise CodecError("depth exceeds bound")
    return root if root is not None else node


def _attach_text(
    record: int, reader: _Reader, dictionaries: DictionarySet, stack: list[_Node]
) -> None:
    reader.offset -= 1
    reader.records -= 1
    text = _read_text(reader, dictionaries, element=True)
    if not stack:
        raise CodecError("text outside an element")
    stack[-1].children.append(text)
    if record & 1:
        stack.pop()


def _read_document_root(reader: _Reader, dictionaries: DictionarySet) -> _Node:
    stack: list[_Node] = []
    root: _Node | None = None
    while reader.offset < len(reader.data):
        record = reader.byte()
        if 0x40 <= record <= 0x77:
            root = _attach_element(record, reader, dictionaries, stack, root)
        elif record == _END_ELEMENT:
            if not stack:
                raise CodecError("unbalanced EndElement")
            stack.pop()
        elif 0x80 <= record <= 0xBD:
            _attach_text(record, reader, dictionaries, stack)
        else:
            raise CodecError("unsupported record")
    if stack:
        raise CodecError("truncated document")
    if root is None:
        raise CodecError("empty document")
    return root


def decode_document(
    payload: bytes, *, limits: Limits = DEFAULT_LIMITS
) -> tuple[str, tuple[str, ...]]:
    """Decode one MC-NBFSE body into XML and the session strings it declared."""
    if not isinstance(payload, bytes) or len(payload) > limits.max_message_bytes:
        raise CodecError("body exceeds bound")
    if not payload:
        raise CodecError("empty body")
    table_size, offset = int31_decode(payload, 0, limit=limits.max_message_bytes)
    if table_size > limits.max_message_bytes:
        raise CodecError("string table exceeds bound")
    table = payload[offset : offset + table_size]
    if len(table) != table_size:
        raise CodecError("truncated string table")
    strings = _read_string_table(table, limits)
    dictionaries = DictionarySet(tuple(strings))
    reader = _Reader(payload[offset + table_size :], limits)
    root = _read_document_root(reader, dictionaries)
    return _serialise(root), tuple(strings)


@dataclass(frozen=True)
class Preamble:
    """The proven ADWS net.tcp preamble and upgrade request."""

    host_uri: str
    content_type: str = "application/negotiate"

    def encode(self) -> bytes:
        uri = self.host_uri.encode("utf-8")
        content = self.content_type.encode("ascii")
        if len(uri) > 2048 or len(content) > 128:
            raise CodecError("preamble value exceeds bound")
        return (
            b"\x00\x01\x00\x01\x02"
            + b"\x02"
            + int31_encode(len(uri))
            + uri
            + b"\x03\x08"
            + b"\x09"
            + int31_encode(len(content))
            + content
        )


def encode_envelope(document: bytes, *, limits: Limits = DEFAULT_LIMITS) -> bytes:
    if len(document) > limits.max_message_bytes:
        raise CodecError("document exceeds bound")
    return bytes([_SIZED_ENVELOPE]) + int31_encode(len(document)) + document


def decode_envelope(frame: bytes, *, limits: Limits = DEFAULT_LIMITS) -> bytes:
    if not frame or frame[0] != _SIZED_ENVELOPE:
        raise CodecError("not a sized envelope")
    size, offset = int31_decode(frame, 1, limit=limits.max_message_bytes)
    payload = frame[offset:]
    if len(payload) != size:
        raise CodecError("envelope length mismatch")
    return payload


def end_message() -> bytes:
    return bytes([_END_MESSAGE])


def upgrade_response(frame: bytes) -> bool:
    return frame == bytes([_UPGRADE_RESPONSE])
