from uuid import uuid4

import pytest
from pydantic import ValidationError

from urm_worker.plugins.capabilities import MembershipWriteOutcome, MembershipWriteRequest


def _request() -> dict[str, object]:
    source = str(uuid4())
    return {
        "member_ref": {"source_id": source, "resource_type": "user", "external_id": str(uuid4())},
        "group_ref": {"source_id": source, "resource_type": "group", "external_id": str(uuid4())},
        "kind": "apply",
    }


def test_membership_references_accept_immutable_targets() -> None:
    request = MembershipWriteRequest.model_validate(_request())
    assert request.kind == "apply"
    assert request.member_ref.source_id == request.group_ref.source_id
    assert MembershipWriteOutcome(changed=True).changed


@pytest.mark.parametrize("problem", ["source", "type", "malformed", "noncanonical"])
def test_membership_references_reject_invalid_targets(problem: str) -> None:
    request = _request()
    group = request["group_ref"]
    assert isinstance(group, dict)
    if problem == "source":
        group["source_id"] = str(uuid4())
    elif problem == "type":
        group["resource_type"] = "user"
    elif problem == "malformed":
        group["external_id"] = "not-a-uuid"
    else:
        group["external_id"] = str(uuid4()).upper()
    with pytest.raises(ValidationError):
        MembershipWriteRequest.model_validate(request)
