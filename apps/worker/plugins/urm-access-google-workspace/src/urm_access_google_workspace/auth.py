"""One delegated service-account path; native signing and refresh off the event loop."""

from __future__ import annotations

import asyncio
import json
from collections.abc import Callable, Mapping
from http import HTTPStatus
from typing import Annotated, Literal, cast

import httpx
from cryptography.exceptions import UnsupportedAlgorithm
from google.auth import exceptions
from google.auth.transport import Request, Response
from google.oauth2.service_account import Credentials
from pydantic import BaseModel, ConfigDict, Field, SecretStr, ValidationError

TOKEN_URI = "https://oauth2.googleapis.com/token"
SCOPES = (
    "https://www.googleapis.com/auth/admin.directory.group.member",
    "https://www.googleapis.com/auth/admin.directory.group.readonly",
    "https://www.googleapis.com/auth/admin.directory.user.readonly",
)
_TIMEOUT = 30
_MIN_TOKEN_LIFETIME = 300
_MAX_TOKEN_LIFETIME = 3600


class GoogleWorkspaceError(RuntimeError):
    """Sanitized credential, transport, protocol or convergence failure."""


class _ServiceAccount(BaseModel):
    # Only signing fields reach the SDK; vendor metadata is neither trusted nor logged.
    model_config = ConfigDict(strict=True)
    type: Literal["service_account"]
    client_email: Annotated[
        str, Field(pattern=r"^[A-Za-z0-9_-]+@[A-Za-z0-9-]+\.iam\.gserviceaccount\.com$")
    ]
    private_key: SecretStr
    private_key_id: Annotated[str, Field(min_length=1, max_length=256)]
    token_uri: Literal["https://oauth2.googleapis.com/token"]
    universe_domain: Literal["googleapis.com"] = "googleapis.com"


class _Token(BaseModel):
    model_config = ConfigDict(strict=True)
    access_token: Annotated[str, Field(min_length=1, max_length=16384, pattern=r"^[\x21-\x7e]+$")]
    token_type: Literal["Bearer"]
    expires_in: Annotated[int, Field(ge=_MIN_TOKEN_LIFETIME, le=_MAX_TOKEN_LIFETIME)]


class _TokenResponse(Response):
    def __init__(self, token: _Token) -> None:
        self._data = json.dumps(token.model_dump()).encode()

    @property
    def status(self) -> int:
        return 200

    @property
    def data(self) -> bytes:
        return self._data

    @property
    def headers(self) -> Mapping[str, str]:
        return {"content-type": "application/json"}


class _TokenRequest(Request):
    """Public google-auth transport adapter, with one bounded OAuth exchange."""

    def __init__(self, client: httpx.Client) -> None:
        self._client = client
        self._used = False

    def __call__(
        self,
        url: str,
        method: str = "GET",
        body: bytes | None = None,
        headers: Mapping[str, str] | None = None,
        timeout: float | None = None,
        **kwargs: object,
    ) -> Response:
        if self._used or url != TOKEN_URI or method != "POST" or kwargs:
            raise GoogleWorkspaceError("Google invalid OAuth exchange")
        self._used = True
        try:
            response = self._client.request(
                method,
                url,
                content=body,
                headers=headers,
                timeout=min(timeout, _TIMEOUT) if timeout is not None else _TIMEOUT,
            )
        except httpx.HTTPError:
            raise GoogleWorkspaceError("Google OAuth transport failure") from None
        if response.status_code != HTTPStatus.OK:
            # Reject before google-auth can retry or log the raw OAuth error body/assertion.
            raise GoogleWorkspaceError("Google OAuth exchange rejected")
        try:
            token = _Token.model_validate_json(response.content)
        except ValidationError:
            raise GoogleWorkspaceError("Google invalid OAuth response") from None
        return _TokenResponse(token)


def delegated_credentials(secret: SecretStr, subject: str) -> Credentials:
    try:
        info = _ServiceAccount.model_validate_json(secret.get_secret_value())
        fields = info.model_dump(exclude={"private_key"})
        fields["private_key"] = info.private_key.get_secret_value()
        # google-auth's public helpers are unannotated. Narrow their documented
        # return types at this library boundary, rather than ignoring the module.
        factory = cast(Callable[..., Credentials], Credentials.from_service_account_info)
        credentials = factory(fields, scopes=SCOPES)
        with_subject = cast(Callable[[str], Credentials], credentials.with_subject)
        return with_subject(subject)
    except (
        ValidationError,
        ValueError,
        TypeError,
        exceptions.GoogleAuthError,
        UnsupportedAlgorithm,
    ):
        raise GoogleWorkspaceError("Google invalid service-account credential") from None


def _refresh(credentials: Credentials) -> None:
    try:
        with httpx.Client(timeout=_TIMEOUT, follow_redirects=False) as client:
            refresh = cast(Callable[[Request], None], credentials.refresh)
            refresh(_TokenRequest(client))
    except (exceptions.GoogleAuthError, ValueError, TypeError):
        raise GoogleWorkspaceError("Google credential refresh failed") from None


async def access_token(credentials: Credentials) -> str:
    if not credentials.valid:
        try:
            async with asyncio.timeout(_TIMEOUT + 5):
                await asyncio.to_thread(_refresh, credentials)
        except TimeoutError:
            raise GoogleWorkspaceError("Google credential refresh timeout") from None
    token = credentials.token
    if not credentials.valid or not isinstance(token, str) or not token:
        raise GoogleWorkspaceError("Google unusable credential")
    return token
