"""Shared fake LDAP connection for managed user state/credential tests."""

from __future__ import annotations

from typing import Any
from uuid import UUID

import ldap3
from urm_directory_ldap.plugin import LdapConfig

ID = "550e8400-e29b-41d4-a716-446655440000"
BIND_DN = "cn=service,dc=example,dc=com"
POLICY_DN = "cn=default,ou=policies,dc=example,dc=com"
AD_DSA = (str(UUID(int=101)), str(UUID(int=102)))


def config(dialect: str = "openldap", *, enabled: bool = True) -> LdapConfig:
    return LdapConfig.model_validate(
        {
            "dialect": dialect,
            "mode": "ldaps",
            "hosts": ["unused"],
            "base_dn": "dc=example,dc=com",
            "bind_dn": BIND_DN,
            "bind_password_ref": "unused",
            "allow_writes": enabled,
        }
    )


def openldap_entry(
    *,
    dn: str = "uid=user,dc=example,dc=com",
    revision: str = "one",
    identity: str = ID,
    locked: bool = False,
) -> dict[str, Any]:
    attributes: dict[str, Any] = {
        "objectClass": ["top", "inetOrgPerson"],
        "uid": ["user"],
        "cn": ["user"],
    }
    if locked:
        attributes["pwdAccountLockedTime"] = ["000001010000Z"]
    return {
        "type": "searchResEntry",
        "dn": dn,
        "attributes": attributes,
        "raw_attributes": {"entryUUID": [identity.encode()], "entryCSN": [revision.encode()]},
    }


def ad_version(usn: str) -> str:
    return f"ad1:{AD_DSA[0]}:{AD_DSA[1]}:{usn}"


def ad_entry(
    *,
    revision: str = "1",
    identity: str = ID,
    account_control: int = 512,
    locked: bool = False,
) -> dict[str, Any]:
    attributes: dict[str, Any] = {
        "objectClass": ["top", "user"],
        "sAMAccountName": ["user"],
        "userAccountControl": [str(account_control)],
    }
    if locked:
        attributes["lockoutTime"] = ["133000000000000000"]
    return {
        "type": "searchResEntry",
        "dn": "cn=user,dc=example,dc=com",
        "attributes": attributes,
        "raw_attributes": {
            "objectGUID": [UUID(identity).bytes_le],
            "uSNChanged": [revision.encode()],
        },
    }


class Connection:
    """Answer RootDSE, bind and entry reads; record every mutating call."""

    def __init__(  # noqa: PLR0913 - explicit fixture knobs for each scenario
        self,
        *,
        before: dict[str, Any],
        after: dict[str, Any] | None = None,
        mechanism_name: str,
        mechanism_before: list[object],
        mechanism_after: list[object] | None = None,
        supported: bool = True,
        bind_identity: str = str(UUID(int=999)),
        dialect: str = "openldap",
        policy_subentry: str | None = POLICY_DN,
        pwd_lockout: object | None = "TRUE",
        policy_read_failure: bool = False,
        duplicate_mechanism: bool = False,
    ) -> None:
        self.strategy_type = ldap3.SYNC
        self.bound = True
        self.auto_referrals = True
        self.result: dict[str, Any] = {"result": 0}
        self.response: list[dict[str, Any]] = []
        self.unbound = False
        self.acknowledged = True
        self.modify_code = 0
        self.modify_calls: list[dict[str, Any]] = []
        self._before = before
        self._after = after
        self._mechanism_name = mechanism_name
        self._mechanism = [mechanism_before]
        if after is not None:
            self._mechanism.append(mechanism_after or [])
        self._supported = supported
        self._bind_identity = bind_identity
        self._dialect = dialect
        self._searched_entries = 0
        self._policy_subentry = policy_subentry
        self._pwd_lockout = pwd_lockout
        self._policy_read_failure = policy_read_failure
        self._duplicate_mechanism = duplicate_mechanism

    def search(  # noqa: PLR0912 - explicit fixture branches for each read shape
        self, base: str, ldap_filter: str, **kwargs: object
    ) -> bool:
        del ldap_filter
        scope = kwargs.get("search_scope")
        attributes_requested = kwargs.get("attributes")
        requested = (
            [str(item) for item in attributes_requested]
            if isinstance(attributes_requested, list)
            else []
        )
        if base == "":
            self.response = [self._root()]
        elif base == BIND_DN:
            self.response = [self._bind()]
        elif base == POLICY_DN:
            if self._policy_read_failure:
                raise RuntimeError("policy read failed")
            policy: dict[str, Any] = {"objectClass": ["pwdPolicy"]}
            if self._pwd_lockout is not None:
                policy["pwdLockout"] = (
                    self._pwd_lockout
                    if isinstance(self._pwd_lockout, list)
                    else [self._pwd_lockout]
                )
            self.response = [
                {
                    "type": "searchResEntry",
                    "dn": POLICY_DN,
                    "attributes": policy,
                    "raw_attributes": {},
                }
            ]
        elif scope == ldap3.BASE and "pwdPolicySubentry" in requested:
            attributes: dict[str, Any] = {"objectClass": ["top"]}
            if self._policy_subentry is not None:
                attributes["pwdPolicySubentry"] = [self._policy_subentry]
            self.response = [
                {
                    "type": "searchResEntry",
                    "dn": base,
                    "attributes": attributes,
                    "raw_attributes": {},
                }
            ]
        elif scope == ldap3.BASE:
            values = self._mechanism.pop(0)
            attributes = {"objectClass": ["top"]}
            if values:
                attributes[self._mechanism_name] = values
                if self._duplicate_mechanism:
                    attributes[self._mechanism_name.lower()] = values
            self.response = [
                {
                    "type": "searchResEntry",
                    "dn": base,
                    "attributes": attributes,
                    "raw_attributes": {},
                }
            ]
        else:
            entry = self._before if self._searched_entries == 0 else self._after
            self._searched_entries += 1
            if entry is None:
                self.response = []
            else:
                self.response = [entry]
        self.result = {"result": 0}
        return True

    def modify(self, dn: str, changes: dict[str, object], *, controls: list[object]) -> bool:
        self.modify_calls.append({"dn": dn, "changes": changes, "controls": controls})
        self.result = {"result": self.modify_code}
        return self.acknowledged

    def _root(self) -> dict[str, Any]:
        control = b"1.3.6.1.1.12" if self._supported else b"1.2.840.113556.1.4.319"
        return {
            "type": "searchResEntry",
            "dn": "",
            "attributes": {"supportedControl": [control.decode()]},
            "raw_attributes": {"supportedControl": [control]},
        }

    def _bind(self) -> dict[str, Any]:
        name = "entryUUID" if self._dialect == "openldap" else "objectGUID"
        wire = (
            self._bind_identity.encode()
            if self._dialect == "openldap"
            else UUID(self._bind_identity).bytes_le
        )
        return {
            "type": "searchResEntry",
            "dn": BIND_DN,
            "attributes": {name: ["bind"]},
            "raw_attributes": {name: [wire]},
        }

    def unbind(self) -> None:
        self.unbound = True
