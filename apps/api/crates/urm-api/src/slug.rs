//! The lowercase-slug rule shared by the named URL-path catalogs.
//!
//! A catalog name is a URL path segment and the SPA labels the field "latin,
//! hyphenated": `^[a-z0-9]+(?:-[a-z0-9]+)*$`, at most [`SLUG_MAX_LENGTH`]
//! characters. Templates and forms name their rows this way; keeping the rule
//! in one place means the two catalogs cannot drift apart.

/// Upper bound on a slug, kept equal to the web console's
/// `PROCESS_NAME_MAX_LENGTH` (`apps/web/src/routes/processes.tsx`).
pub(crate) const SLUG_MAX_LENGTH: usize = 80;

/// The reason `name` is not a valid slug, or `None` when it is.
pub(crate) fn slug_problem(name: &str) -> Option<String> {
    if name.is_empty() {
        return Some("name must not be blank".to_owned());
    }
    if name.len() > SLUG_MAX_LENGTH {
        return Some(format!("name must be at most {SLUG_MAX_LENGTH} characters"));
    }
    let is_slug = !name.starts_with('-')
        && !name.ends_with('-')
        && !name.contains("--")
        && name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-');
    if !is_slug {
        return Some(
            "name must be a lowercase slug of latin letters, digits and single hyphens".to_owned(),
        );
    }
    None
}
