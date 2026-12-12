"""Keycloak Admin REST actions against a disposable, uniquely named realm.

Set HARNESS_KEYCLOAK_URL, HARNESS_KEYCLOAK_ADMIN_USER and
HARNESS_KEYCLOAK_ADMIN_PASSWORD. The bootstrap administrator only creates and
deletes this test's realm; product actions use a realm-scoped service account.
"""

from __future__ import annotations

import asyncio
import json
import os
import secrets
from collections.abc import AsyncIterator
from dataclasses import dataclass, field
from http import HTTPStatus
from typing import Any, cast
from uuid import uuid4

import httpx
import pytest
import pytest_asyncio
from temporalio.exceptions import ApplicationError
from urm_idp_keycloak import plugin

from urm_worker.plugins import ActionContext, Secret, SecretRef, find_action
from urm_worker.plugins.resources import (
    ResourceCollectionRef,
    ResourceCollectionTarget,
    ResourceExpectationPresent,
    ResourceObjectTarget,
    ResourceOperationRequest,
    ResourceOperationResult,
    ResourcePreconditions,
    ResourceRef,
)
from urm_worker.template_activities import resolve_action_inputs

pytestmark = [
    pytest.mark.contract,
    pytest.mark.asyncio(loop_scope="session"),
    pytest.mark.skipif(
        not os.environ.get("HARNESS_KEYCLOAK_URL"),
        reason="HARNESS_KEYCLOAK_URL is required for live Keycloak acceptance",
    ),
]


@dataclass
class KeycloakRealm:
    admin: httpx.AsyncClient
    base_url: str
    name: str
    source: dict[str, object]
    client_secret: str = field(repr=False)
    password: str = field(repr=False)

    async def api(self, method: str, path: str, body: object | None = None) -> httpx.Response:
        response = await self.admin.request(method, f"admin/realms/{self.name}/{path}", json=body)
        response.raise_for_status()
        return response

    async def invoke(self, name: str, **inputs: object) -> dict[str, Any]:
        async def resolve(ref: SecretRef) -> Secret:
            values = {"proof-client-secret": self.client_secret, "proof-password": self.password}
            return Secret(values[str(ref).removeprefix("secret://")])

        resolved = await resolve_action_inputs(
            {"source": self.source, **inputs},
            resolve_source=None,
            secret_resolver=resolve,
        )
        result = await find_action(f"keycloak.{name}").invoke(
            ActionContext(secret_resolver=resolve), resolved
        )
        return result.model_dump(mode="json")

    async def password_login(self, username: str) -> httpx.Response:
        async with httpx.AsyncClient(timeout=15) as client:
            return await client.post(
                f"{self.base_url}/realms/{self.name}/protocol/openid-connect/token",
                data={
                    "grant_type": "password",
                    "client_id": "proof-login",
                    "username": username,
                    "password": self.password,
                },
            )


@pytest_asyncio.fixture
async def realm() -> AsyncIterator[KeycloakRealm]:
    base_url = os.environ["HARNESS_KEYCLOAK_URL"].rstrip("/")
    name = f"urm-proof-{uuid4().hex}"
    client_secret = secrets.token_urlsafe(32)
    password = secrets.token_urlsafe(32)
    async with httpx.AsyncClient(base_url=f"{base_url}/", timeout=30) as admin:
        token = await admin.post(
            "realms/master/protocol/openid-connect/token",
            data={
                "grant_type": "password",
                "client_id": "admin-cli",
                "username": os.environ.get("HARNESS_KEYCLOAK_ADMIN_USER", "admin"),
                "password": os.environ["HARNESS_KEYCLOAK_ADMIN_PASSWORD"],
            },
        )
        token.raise_for_status()
        admin.headers["Authorization"] = f"Bearer {token.json()['access_token']}"
        response = await admin.post(
            "admin/realms",
            json={
                "realm": name,
                "enabled": True,
                "bruteForceProtected": True,
                "clients": [
                    {
                        "clientId": "proof-service",
                        "secret": client_secret,
                        "serviceAccountsEnabled": True,
                        "publicClient": False,
                        "standardFlowEnabled": False,
                    },
                    {
                        "clientId": "proof-login",
                        "publicClient": True,
                        "directAccessGrantsEnabled": True,
                        "standardFlowEnabled": True,
                        "redirectUris": ["http://127.0.0.1/*"],
                    },
                ],
                "users": [
                    {
                        "username": "otp-proof",
                        "email": "otp-proof@example.com",
                        "firstName": "OTP",
                        "lastName": "Proof",
                        "enabled": True,
                        "emailVerified": True,
                        "credentials": [
                            {"type": "password", "value": password, "temporary": False},
                            {
                                "type": "otp",
                                "userLabel": "proof authenticator",
                                "secretData": json.dumps({"value": secrets.token_hex(20)}),
                                "credentialData": json.dumps(
                                    {
                                        "subType": "totp",
                                        "digits": 6,
                                        "counter": 0,
                                        "period": 30,
                                        "algorithm": "HmacSHA1",
                                    }
                                ),
                            },
                        ],
                    }
                ],
            },
        )
        response.raise_for_status()
        source: dict[str, object] = {
            "base_url": base_url,
            "realm": name,
            "client_id": "proof-service",
            "client_secret_ref": "proof-client-secret",
            "allow_writes": True,
            "allow_insecure_http": base_url.startswith("http://"),
        }
        fixture = KeycloakRealm(admin, base_url, name, source, client_secret, password)
        try:
            profile = (await fixture.api("GET", "users/profile")).json()
            profile["unmanagedAttributePolicy"] = "ENABLED"
            await fixture.api("PUT", "users/profile", profile)
            clients = (await fixture.api("GET", "clients")).json()
            service = next(item for item in clients if item["clientId"] == "proof-service")
            management = next(item for item in clients if item["clientId"] == "realm-management")
            account = (
                await fixture.api("GET", f"clients/{service['id']}/service-account-user")
            ).json()
            roles = (await fixture.api("GET", f"clients/{management['id']}/roles")).json()
            permitted = {"manage-users", "query-users", "view-users", "query-groups", "view-realm"}
            await fixture.api(
                "POST",
                f"users/{account['id']}/role-mappings/clients/{management['id']}",
                [role for role in roles if role["name"] in permitted],
            )
            yield fixture
        finally:
            deleted = await admin.delete(f"admin/realms/{name}")
            deleted.raise_for_status()


async def test_account_password_sessions_groups_and_roles(realm: KeycloakRealm) -> None:
    created = await realm.api(
        "POST",
        "users",
        {
            "username": "managed-proof",
            "email": "managed-proof@example.com",
            "firstName": "Managed",
            "lastName": "Proof",
            "enabled": True,
        },
    )
    user_id = created.headers["Location"].rsplit("/", 1)[-1]
    found = await realm.invoke("find_user", username="managed-proof")
    assert found["user_id"] == user_id
    original = (await realm.api("GET", f"users/{user_id}")).json()
    original["attributes"] = {"proof": ["preserved"]}
    await realm.api("PUT", f"users/{user_id}", original)
    await realm.api("PUT", f"users/{user_id}", {**original, "firstName": "Changed"})
    observed = (await realm.api("GET", f"users/{user_id}")).json()
    assert observed["firstName"] == "Changed"
    assert observed["attributes"]["proof"] == ["preserved"]
    await realm.invoke(
        "reset_password", user_id=user_id, password="secret://proof-password", temporary=False
    )
    assert (await realm.password_login("managed-proof")).status_code == HTTPStatus.OK
    assert (await realm.api("GET", f"users/{user_id}/sessions")).json()
    await realm.invoke("logout_sessions", user_id=user_id)
    assert (await realm.api("GET", f"users/{user_id}/sessions")).json() == []
    await realm.invoke("set_user_enabled", user_id=user_id, enabled=False)
    assert (await realm.password_login("managed-proof")).status_code == HTTPStatus.BAD_REQUEST
    await realm.invoke("set_user_enabled", user_id=user_id, enabled=True)
    assert (await realm.password_login("managed-proof")).status_code == HTTPStatus.OK
    await realm.invoke("unlock_user", user_id=user_id)
    group = await realm.api("POST", "groups", {"name": "proof-group"})
    group_id = group.headers["Location"].rsplit("/", 1)[1]
    await realm.invoke("join_group", user_id=user_id, group_id=group_id)
    await realm.invoke("join_group", user_id=user_id, group_id=group_id)
    assert any(
        item["id"] == group_id
        for item in (await realm.api("GET", f"users/{user_id}/groups")).json()
    )
    await realm.invoke("leave_group", user_id=user_id, group_id=group_id)
    assert not (await realm.api("GET", f"users/{user_id}/groups")).json()
    await realm.api("POST", "roles", {"name": "proof-role"})
    await realm.invoke("grant_realm_role", user_id=user_id, role_name="proof-role")
    await realm.invoke("grant_realm_role", user_id=user_id, role_name="proof-role")
    roles = (await realm.api("GET", f"users/{user_id}/role-mappings/realm")).json()
    assert any(role["name"] == "proof-role" for role in roles)
    await realm.invoke("revoke_realm_role", user_id=user_id, role_name="proof-role")
    roles = (await realm.api("GET", f"users/{user_id}/role-mappings/realm")).json()
    assert not any(role["name"] == "proof-role" for role in roles)


async def test_reset_otp_preserves_password_and_requires_enrolment(realm: KeycloakRealm) -> None:
    user = await realm.invoke("find_user", username="otp-proof")
    user_id = user["user_id"]
    before = (await realm.api("GET", f"users/{user_id}/credentials")).json()
    password_ids = {item["id"] for item in before if item["type"] == "password"}
    assert password_ids
    assert any(item["type"] == "otp" for item in before)
    original = (await realm.api("GET", f"users/{user_id}")).json()
    original["requiredActions"] = ["UPDATE_PASSWORD"]
    await realm.api("PUT", f"users/{user_id}", original)
    result = await realm.invoke("reset_otp", user_id=user_id)
    assert result["removed_count"] == 1
    assert result["reconfigure_required"] is True
    after = (await realm.api("GET", f"users/{user_id}/credentials")).json()
    assert not any(item["type"] == "otp" for item in after)
    assert {item["id"] for item in after if item["type"] == "password"} == password_ids
    state = (await realm.api("GET", f"users/{user_id}")).json()
    assert set(state["requiredActions"]) == {"UPDATE_PASSWORD", "CONFIGURE_TOTP"}
    repeated = await realm.invoke("reset_otp", user_id=user_id)
    assert repeated["removed_count"] == 0
    assert (await realm.password_login("otp-proof")).status_code == HTTPStatus.BAD_REQUEST
    # Finish the already-asserted required action as the test administrator so
    # a successful password login proves the password itself was not changed.
    state["requiredActions"] = []
    await realm.api("PUT", f"users/{user_id}", state)
    assert (await realm.password_login("otp-proof")).status_code == HTTPStatus.OK


async def test_read_only_and_missing_permission_leave_otp_intact(realm: KeycloakRealm) -> None:
    user = await realm.invoke("find_user", username="otp-proof")
    user_id = user["user_id"]
    realm.source["allow_writes"] = False
    with pytest.raises(ApplicationError):
        await realm.invoke("reset_otp", user_id=user_id)
    realm.source["allow_writes"] = True
    clients = (await realm.api("GET", "clients")).json()
    service = next(item for item in clients if item["clientId"] == "proof-service")
    management = next(item for item in clients if item["clientId"] == "realm-management")
    account = (await realm.api("GET", f"clients/{service['id']}/service-account-user")).json()
    roles = (
        await realm.api("GET", f"users/{account['id']}/role-mappings/clients/{management['id']}")
    ).json()
    await realm.api(
        "DELETE", f"users/{account['id']}/role-mappings/clients/{management['id']}", roles
    )
    with pytest.raises(ApplicationError):
        await realm.invoke("reset_otp", user_id=user_id)
    credentials = cast(
        list[dict[str, object]], (await realm.api("GET", f"users/{user_id}/credentials")).json()
    )
    assert any(item["type"] == "otp" for item in credentials)


async def test_resource_create_user_and_native_duplicate_races(realm: KeycloakRealm) -> None:
    async def resolve(_ref: SecretRef) -> Secret:
        return Secret(realm.client_secret)

    request = ResourceOperationRequest(
        target=ResourceCollectionTarget(
            kind="collection", ref=ResourceCollectionRef(source_id=uuid4(), resource_type="user")
        ),
        operation="create",
        required_guarantee="create",
        values={
            "username": "resource-proof",
            "email": "resource-proof@example.com",
            "first_name": "Resource",
            "last_name": "Proof",
            "enabled": True,
        },
    )
    result = cast(
        ResourceOperationResult,
        await plugin.resource_create_user(
            ActionContext(secret_resolver=resolve),
            plugin.ResourceCreateUserIn(
                config=plugin.KeycloakConfig.model_validate(realm.source), request=request
            ),
        ),
    )
    assert result.resource is not None
    user = (await realm.api("GET", f"users/{result.resource.ref.external_id}")).json()
    assert user["username"] == "resource-proof"
    for path, body in (
        (
            "users",
            {
                "username": "raced-user",
                "email": "raced@example.com",
                "firstName": "Race",
                "lastName": "Proof",
                "enabled": True,
            },
        ),
        ("groups", {"name": "raced-group"}),
    ):
        responses = await asyncio.gather(
            *(realm.admin.post(f"admin/realms/{realm.name}/{path}", json=body) for _ in range(2))
        )
        assert sorted(response.status_code for response in responses) == [201, 409]
        winner = next(
            response for response in responses if response.status_code == HTTPStatus.CREATED
        )
        identity = winner.headers["Location"].rsplit("/", 1)[-1]
        assert identity
        assert (await realm.api("GET", f"{path}/{identity}")).json()["id"] == identity


async def test_native_stale_if_match_does_not_guard_user_group_writes(realm: KeycloakRealm) -> None:
    for path, body, change in (
        (
            "users",
            {
                "username": "conditional-proof",
                "email": "conditional@example.com",
                "firstName": "Before",
                "lastName": "Proof",
                "enabled": True,
            },
            {"firstName": "Changed"},
        ),
        ("groups", {"name": "conditional-proof"}, {"name": "conditional-proof-renamed"}),
    ):
        created = await realm.api("POST", path, body)
        identity = created.headers["Location"].rsplit("/", 1)[-1]
        url = f"admin/realms/{realm.name}/{path}/{identity}"
        observed = (await realm.api("GET", f"{path}/{identity}")).json()
        updated = await realm.admin.put(
            url, json={**observed, **change}, headers={"If-Match": '"stale-proof"'}
        )
        updated.raise_for_status()
        current = (await realm.api("GET", f"{path}/{identity}")).json()
        assert all(current[key] == value for key, value in change.items())
        deleted = await realm.admin.delete(url, headers={"If-Match": '"stale-proof"'})
        deleted.raise_for_status()
        assert (await realm.admin.get(url)).status_code == HTTPStatus.NOT_FOUND


async def test_resource_create_root_group_scoped_service(realm: KeycloakRealm) -> None:
    async def resolve(_ref: SecretRef) -> Secret:
        return Secret(realm.client_secret)

    source_id = uuid4()
    request = ResourceOperationRequest(
        target=ResourceCollectionTarget(
            kind="collection", ref=ResourceCollectionRef(source_id=source_id, resource_type="group")
        ),
        operation="create",
        required_guarantee="create",
        values={"name": "resource-root-group"},
    )
    result = cast(
        ResourceOperationResult,
        await plugin.resource_create_group(
            ActionContext(secret_resolver=resolve),
            plugin.ResourceCreateGroupIn(
                config=plugin.KeycloakConfig.model_validate(realm.source), request=request
            ),
        ),
    )
    assert result.resource is not None
    assert result.resource.ref.source_id == source_id
    identity = result.resource.ref.external_id
    observed = (await realm.api("GET", f"groups/{identity}")).json()
    assert observed["id"] == identity
    assert observed["name"] == "resource-root-group"
    assert observed["path"] == "/resource-root-group"
    assert result.resource.attributes["name"] == observed["name"]


async def test_native_partial_profile_put_preserves_unrelated_fields(realm: KeycloakRealm) -> None:
    created = await realm.api(
        "POST",
        "users",
        {
            "username": "partial-profile-proof",
            "email": "partial-profile@example.com",
            "firstName": "Before",
            "lastName": "Original",
            "enabled": True,
            "emailVerified": True,
            "requiredActions": ["VERIFY_EMAIL"],
            "attributes": {"proof-unmanaged": ["preserve"]},
        },
    )
    identity = created.headers["Location"].rsplit("/", 1)[-1]
    before = (await realm.api("GET", f"users/{identity}")).json()
    assert before["username"] == "partial-profile-proof"
    assert before["email"] == "partial-profile@example.com"
    assert before["enabled"] is True
    assert before["emailVerified"] is True
    assert "VERIFY_EMAIL" in before["requiredActions"]
    assert before["attributes"]["proof-unmanaged"] == ["preserve"]
    await realm.api("PUT", f"users/{identity}", {"firstName": "After", "lastName": "Changed"})
    after = (await realm.api("GET", f"users/{identity}")).json()
    assert after["id"] == identity
    assert after["firstName"] == "After"
    assert after["lastName"] == "Changed"
    for field_name in (
        "username",
        "email",
        "enabled",
        "emailVerified",
        "requiredActions",
        "attributes",
    ):
        assert after.get(field_name) == before.get(field_name)


async def test_resource_observed_profile_update(realm: KeycloakRealm) -> None:
    async def resolve(_ref: SecretRef) -> Secret:
        return Secret(realm.client_secret)

    created = await realm.api(
        "POST",
        "users",
        {
            "username": "resource-profile",
            "email": "profile@example.com",
            "firstName": "Before",
            "lastName": "Original",
            "enabled": True,
        },
    )
    identity = created.headers["Location"].rsplit("/", 1)[-1]
    request = ResourceOperationRequest(
        target=ResourceObjectTarget(
            kind="object",
            ref=ResourceRef(source_id=uuid4(), resource_type="user", external_id=identity),
        ),
        operation="update_profile",
        required_guarantee="observed_precondition",
        values={"first_name": "After", "last_name": "Changed"},
        preconditions=ResourcePreconditions(
            expectations={
                "first_name": ResourceExpectationPresent(kind="present", value="Before"),
                "last_name": ResourceExpectationPresent(kind="present", value="Original"),
            }
        ),
    )
    result = cast(
        ResourceOperationResult,
        await plugin.resource_update_profile(
            ActionContext(secret_resolver=resolve),
            plugin.ResourceUpdateProfileIn(
                config=plugin.KeycloakConfig.model_validate(realm.source), request=request
            ),
        ),
    )
    assert result.resource is not None
    assert result.resource.ref.external_id == identity
    observed = (await realm.api("GET", f"users/{identity}")).json()
    assert observed["firstName"] == "After"
    assert observed["lastName"] == "Changed"
    assert observed["email"] == "profile@example.com"
