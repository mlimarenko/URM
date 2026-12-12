"""The parsed execution snapshot enforces channel/config consistency itself."""

import pytest
from pydantic import ValidationError

from urm_worker.graph import NotificationRule


@pytest.mark.parametrize(
    ("channels", "smtp"),
    [
        (["smtp"], None),
        (
            ["portal"],
            {
                "source_id": "bf5bce7e-95e0-456c-ac24-7b402f35cc39",
                "recipients": ["qa@example.invalid"],
            },
        ),
    ],
)
def test_parsed_rule_rejects_missing_or_unused_smtp(
    channels: list[str], smtp: dict[str, object] | None
) -> None:
    with pytest.raises(ValidationError):
        NotificationRule.model_validate(
            {
                "id": "done",
                "event": "run.succeeded",
                "subject": "Done",
                "body": "literal",
                "channels": channels,
                "smtp": smtp,
            }
        )
