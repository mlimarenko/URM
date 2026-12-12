"""Authorized-key PS256 exchange; fixed origins and sanitized bounded transport."""

from __future__ import annotations

import asyncio
import time
from datetime import UTC, datetime
from http import HTTPStatus
from typing import Annotated

import httpx
import jwt
from cryptography.exceptions import UnsupportedAlgorithm
from cryptography.hazmat.primitives import serialization
from cryptography.hazmat.primitives.asymmetric import rsa
from pydantic import BaseModel, ConfigDict, Field, SecretStr, ValidationError

TOKEN_URI = "https://iam.api.cloud.yandex.net/iam/v1/tokens"
ORGANIZATION_URI = (
    "https://organization-manager.api.cloud.yandex.net/organization-manager/v1/organizations/"
)
ROLES_URI = "https://iam.api.cloud.yandex.net/iam/v1/roles"
OPERATIONS_URI = "https://operation.api.cloud.yandex.net/operations/"
ACTION_TIMEOUT = 120
_BODY_LIMIT = 2_000_000
_MAX_TOKEN_LIFETIME = 12 * 3600
_MIN_RSA_BITS = 2048
type Identity = Annotated[str, Field(min_length=1, max_length=50, pattern=r"^[A-Za-z0-9_-]+$")]


class YandexCloudError(RuntimeError):
    """Sanitized boundary failure, without vendor bodies or credential material."""


class AmbiguousWriteError(YandexCloudError):
    """A single delta may have applied; only a fresh observation can establish success."""


class _Key(BaseModel):
    # Authorized-key files also carry public metadata; only these signing fields are used.
    model_config = ConfigDict(strict=True)
    id: Identity
    service_account_id: Identity
    private_key: SecretStr


class _Token(BaseModel):
    model_config = ConfigDict(strict=True)
    iam_token: Annotated[str, Field(min_length=1, max_length=16384, pattern=r"^[\x21-\x7e]+$")] = (
        Field(alias="iamToken")
    )
    expires_at: Annotated[str, Field(max_length=64)] = Field(alias="expiresAt")


def parse[T: BaseModel](body: bytes, model: type[T]) -> T:
    try:
        return model.model_validate_json(body)
    except ValidationError:
        raise YandexCloudError("Yandex invalid response") from None


def _assertion(secret: SecretStr) -> str:
    try:
        key = _Key.model_validate_json(secret.get_secret_value())
        private = serialization.load_pem_private_key(
            key.private_key.get_secret_value().encode(), password=None
        )
        if not isinstance(private, rsa.RSAPrivateKey) or private.key_size < _MIN_RSA_BITS:
            raise ValueError("Invalid signing key")
        now = int(time.time())
        return jwt.encode(
            {"iss": key.service_account_id, "aud": TOKEN_URI, "iat": now, "exp": now + 3600},
            private,
            algorithm="PS256",
            headers={"kid": key.id},
        )
    except (ValidationError, ValueError, TypeError, UnsupportedAlgorithm, jwt.PyJWTError):
        raise YandexCloudError("Yandex invalid authorized key") from None


async def request(
    client: httpx.AsyncClient,
    url: str,
    *,
    token: str = "",
    params: dict[str, str | int] | None = None,
    body: dict[str, object] | None = None,
) -> bytes:
    method = "POST" if body is not None else "GET"
    mutation = body is not None and url != TOKEN_URI
    try:
        async with client.stream(
            method,
            url,
            headers={"Authorization": f"Bearer {token}"} if token else {},
            params=params,
            json=body,
        ) as response:
            _check_status(response.status_code, mutation)
            data = bytearray()
            async for chunk in response.aiter_bytes():
                data.extend(chunk)
                if len(data) > _BODY_LIMIT:
                    raise YandexCloudError("Yandex response limit exceeded")
            if token and token.encode() in data:
                raise YandexCloudError("Yandex response contains credential material")
            return bytes(data)
    except httpx.HTTPError:
        if mutation:
            raise AmbiguousWriteError(
                "Yandex delta transport failure; observe before retry"
            ) from None
        raise YandexCloudError("Yandex transport failure") from None


def _check_status(status: int, mutation: bool) -> None:
    if status == HTTPStatus.OK:
        return
    if mutation and (status == HTTPStatus.CONFLICT or status >= HTTPStatus.INTERNAL_SERVER_ERROR):
        raise AmbiguousWriteError("Yandex ambiguous delta; observe before retry")
    category = {
        401: "authentication",
        403: "authorization",
        404: "inaccessible resource",
        429: "rate limit",
    }.get(status, "protocol or server")
    raise YandexCloudError(f"Yandex {category} failure (HTTP {status})")


async def access_token(client: httpx.AsyncClient, secret: SecretStr) -> str:
    assertion = await asyncio.to_thread(_assertion, secret)
    token = parse(await request(client, TOKEN_URI, body={"jwt": assertion}), _Token)
    try:
        expires = datetime.fromisoformat(token.expires_at.replace("Z", "+00:00"))
        if expires.tzinfo is None:
            raise ValueError("Missing timezone")
        lifetime = (expires - datetime.now(UTC)).total_seconds()
        if not ACTION_TIMEOUT < lifetime <= _MAX_TOKEN_LIFETIME + 60:
            raise ValueError("Invalid lifetime")
    except ValueError:
        raise YandexCloudError("Yandex invalid IAM token expiry") from None
    return token.iam_token
