//! Canonical backend directory identities.

use sqlx::types::Uuid;

/// Accept only the canonical lowercase hyphenated UUID representation.
pub(crate) fn canonical_directory_id(value: &str) -> bool {
    value.parse::<Uuid>().is_ok_and(|id| !id.is_nil() && id.to_string() == value)
}

#[cfg(test)]
mod tests {
    use super::canonical_directory_id;

    #[test]
    fn canonical_uuid_requires_exact_roundtrip() {
        let id = uuid::uuid!("550e8400-e29b-41d4-a716-446655440000");
        assert!(canonical_directory_id(&id.to_string()));
        assert!(!canonical_directory_id(&uuid::Uuid::nil().to_string()), "nil is not an identity");
        assert!(
            !canonical_directory_id(&id.to_string().to_uppercase()),
            "case is part of the form"
        );
        assert!(!canonical_directory_id(&id.simple().to_string()), "hyphenation is required");
        assert!(!canonical_directory_id(&format!("{{{id}}}")), "braces are not canonical");
        assert!(!canonical_directory_id(&format!(" {id}")), "padding is not canonical");
        assert!(!canonical_directory_id("not-a-uuid"));
    }
}
