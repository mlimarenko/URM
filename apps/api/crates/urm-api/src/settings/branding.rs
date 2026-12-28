//! Public presentation settings; never exposes the administrative settings catalog.

use std::io::Cursor;

use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use image::{ImageFormat, ImageReader, Limits};
use serde::{Deserialize, Serialize};
use sqlx::Row as _;
use utoipa::ToSchema;
use uuid::Uuid;

use super::{SettingsError, insert_audit_event};
use crate::{
    AppState,
    rbac::{Guard, SettingsManage},
};

const MAX_IMAGE_BYTES: usize = 262_144;
const DEFAULT_LOGO: &[u8] = include_bytes!("branding.svg");
static DECODERS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);

pub(crate) fn router() -> Router<AppState> {
    Router::new()
        .route("/api/branding", get(get_branding))
        .route("/api/settings/branding", axum::routing::put(put_branding).delete(reset_branding))
        .layer(DefaultBodyLimit::max(720_000))
}

pub(crate) fn asset_router() -> Router<AppState> {
    Router::new()
        .route("/api/branding/{version}/{asset}", get(get_branding_asset))
        .layer(axum::middleware::from_fn(asset_cache_control))
}

async fn asset_cache_control(
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    let mut response = next.run(request).await;
    response
        .headers_mut()
        .entry(header::CACHE_CONTROL)
        .or_insert(axum::http::HeaderValue::from_static("no-store"));
    response
}

#[derive(Serialize, ToSchema)]
pub(crate) struct Branding {
    light_primary: String,
    dark_primary: String,
    light_foreground: String,
    dark_foreground: String,
    version: Uuid,
    custom_logo: bool,
    custom_favicon: bool,
    logo_url: String,
    favicon_url: String,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct BrandingInput {
    light_primary: String,
    dark_primary: String,
    /// Base64 PNG, at most 256 KiB decoded, 1024 per dimension and 1 megapixel.
    /// Omit or null keeps the logo; an empty string clears it.
    logo_base64: Option<String>,
    /// Same PNG limits as the logo; sanitized to a thumbnail up to 64 pixels.
    /// Omit or null keeps the favicon; an empty string clears it.
    favicon_base64: Option<String>,
}

#[derive(Serialize, ToSchema)]
#[schema(format = Binary)]
pub(crate) struct BrandingImage(String);

fn invalid(message: &str) -> SettingsError {
    SettingsError::InvalidInput(message.to_owned())
}

fn luminance(color: &str, hover_surface: Option<f64>) -> Result<f64, SettingsError> {
    if color.len() != 7
        || !color.starts_with('#')
        || !color.as_bytes()[1..].iter().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(b))
    {
        return Err(invalid("colors must use lowercase #rrggbb syntax"));
    }
    let mut channels = [0.0; 3];
    for (index, channel) in channels.iter_mut().enumerate() {
        let value = f64::from(
            u8::from_str_radix(&color[1 + index * 2..3 + index * 2], 16)
                .map_err(|_| invalid("invalid color"))?,
        ) / 255.0;
        // The shared button's hover uses primary/90. White and black bound
        // the possible theme surfaces without relying on a single card color.
        let value = hover_surface.map_or(value, |surface| value * 0.9 + surface * 0.1);
        *channel =
            if value <= 0.04045 { value / 12.92 } else { ((value + 0.055) / 1.055).powf(2.4) };
    }
    Ok(channels[0] * 0.2126 + channels[1] * 0.7152 + channels[2] * 0.0722)
}

fn foreground(color: &str) -> String {
    if luminance(color, None).expect("stored canonical color") > 0.179 {
        "#000000"
    } else {
        "#ffffff"
    }
    .to_owned()
}

fn validate_colors(input: &BrandingInput) -> Result<(), SettingsError> {
    let light = luminance(&input.light_primary, None)?;
    let dark = luminance(&input.dark_primary, None)?;
    // Text-primary appears on the shell's light and dark surfaces. Foreground
    // generation alone cannot make those standalone labels accessible.
    if (luminance("#f5f5f5", None)? + 0.05) / (light + 0.05) < 4.5
        || (dark + 0.05) / (luminance("#262626", None)? + 0.05) < 4.5
        || 1.05 / (luminance(&input.light_primary, Some(1.0))? + 0.05) < 4.5
        || (luminance(&input.dark_primary, Some(0.0))? + 0.05) / 0.05 < 4.5
    {
        return Err(invalid(
            "primary colors need 4.5:1 contrast on theme surfaces and button hover",
        ));
    }
    Ok(())
}

fn png_dimensions(bytes: &[u8]) -> Result<(u32, u32), SettingsError> {
    if bytes.len() > MAX_IMAGE_BYTES
        || bytes.len() < 33
        || !bytes.starts_with(b"\x89PNG\r\n\x1a\n")
        || &bytes[8..16] != b"\0\0\0\rIHDR"
    {
        return Err(invalid("upload must be a PNG of at most 256 KiB"));
    }
    let width = u32::from_be_bytes(bytes[16..20].try_into().expect("four bytes"));
    let height = u32::from_be_bytes(bytes[20..24].try_into().expect("four bytes"));
    if width == 0
        || height == 0
        || width > 1024
        || height > 1024
        || u64::from(width) * u64::from(height) > 1_000_000
    {
        return Err(invalid("PNG dimensions exceed 1024 or one megapixel"));
    }
    let mut offset = 8;
    while bytes.len() - offset >= 12 {
        let length =
            u32::from_be_bytes(bytes[offset..offset + 4].try_into().expect("four bytes")) as usize;
        let end = offset
            .checked_add(length)
            .and_then(|v| v.checked_add(12))
            .filter(|v| *v <= bytes.len())
            .ok_or_else(|| invalid("malformed PNG chunk"))?;
        let kind = &bytes[offset + 4..offset + 8];
        if !matches!(
            kind,
            b"IHDR" | b"PLTE" | b"IDAT" | b"IEND" | b"tRNS" | b"gAMA" | b"cHRM" | b"sRGB" | b"pHYs"
        ) {
            return Err(invalid("PNG metadata and animation chunks are not supported"));
        }
        if kind == b"IEND" {
            return if length == 0 && end == bytes.len() {
                Ok((width, height))
            } else {
                Err(invalid("trailing PNG content is not allowed"))
            };
        }
        offset = end;
    }
    Err(invalid("PNG must end with IEND"))
}

fn sanitize_image(encoded: &str, favicon: bool) -> Result<Vec<u8>, SettingsError> {
    if encoded.len() > MAX_IMAGE_BYTES.div_ceil(3) * 4 {
        return Err(invalid("encoded image is too large"));
    }
    let bytes = STANDARD.decode(encoded).map_err(|_| invalid("image must be base64 PNG bytes"))?;
    png_dimensions(&bytes)?;
    let mut reader = ImageReader::with_format(Cursor::new(bytes), ImageFormat::Png);
    let mut limits = Limits::default();
    limits.max_image_width = Some(1024);
    limits.max_image_height = Some(1024);
    limits.max_alloc = Some(16 * 1024 * 1024);
    reader.limits(limits);
    let image = reader.decode().map_err(|_| invalid("malformed PNG image"))?;
    let image = if favicon { image.thumbnail(64, 64) } else { image };
    let mut output = Cursor::new(Vec::new());
    image.write_to(&mut output, ImageFormat::Png).map_err(|_| invalid("PNG encoding failed"))?;
    Ok(output.into_inner())
}

async fn read_branding<'e>(
    executor: impl sqlx::Executor<'e, Database = sqlx::Postgres>,
) -> Result<Branding, SettingsError> {
    let row = sqlx::query("select light_primary, dark_primary, version, logo_png is not null as custom_logo, favicon_png is not null as custom_favicon from branding where singleton")
        .fetch_one(executor).await.map_err(|e| SettingsError::Database(e.to_string()))?;
    let light_primary: String = row.get("light_primary");
    let dark_primary: String = row.get("dark_primary");
    let version: Uuid = row.get("version");
    Ok(Branding {
        light_foreground: foreground(&light_primary),
        dark_foreground: foreground(&dark_primary),
        light_primary,
        dark_primary,
        version,
        custom_logo: row.get("custom_logo"),
        custom_favicon: row.get("custom_favicon"),
        logo_url: format!("/api/branding/{version}/logo"),
        favicon_url: format!("/api/branding/{version}/favicon"),
    })
}

#[utoipa::path(get, path = "/api/branding", tag = "settings", responses((status = 200, body = Branding), (status = 500, body = String)))]
pub(crate) async fn get_branding(State(state): State<AppState>) -> Result<Response, SettingsError> {
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(read_branding(&state.pool).await?))
        .into_response())
}

#[utoipa::path(get, path = "/api/branding/{version}/{asset}", tag = "settings", params(("version" = Uuid, Path), ("asset" = String, Path, description = "logo or favicon")), responses((status = 200, content((inline(BrandingImage) = "image/png"), (inline(BrandingImage) = "image/svg+xml"))), (status = 400, body = String), (status = 404), (status = 500, body = String)))]
pub(crate) async fn get_branding_asset(
    State(state): State<AppState>,
    Path((version, asset)): Path<(Uuid, String)>,
) -> Result<Response, SettingsError> {
    if asset != "logo" && asset != "favicon" {
        return Ok(StatusCode::NOT_FOUND.into_response());
    }
    let row =
        sqlx::query("select logo_png, favicon_png from branding where singleton and version = $1")
            .bind(version)
            .fetch_optional(&state.pool)
            .await
            .map_err(|e| SettingsError::Database(e.to_string()))?;
    let Some(row) = row else {
        return Ok(([(header::CACHE_CONTROL, "no-store")], StatusCode::NOT_FOUND).into_response());
    };
    let png: Option<Vec<u8>> = row.get(if asset == "logo" { "logo_png" } else { "favicon_png" });
    let (content_type, bytes) =
        png.map_or_else(|| ("image/svg+xml", DEFAULT_LOGO.to_vec()), |bytes| ("image/png", bytes));
    Ok((
        [
            (header::CONTENT_TYPE, content_type),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (header::CACHE_CONTROL, "public, max-age=31536000, immutable"),
        ],
        bytes,
    )
        .into_response())
}

#[utoipa::path(put, path = "/api/settings/branding", tag = "settings", security(("session" = [])), request_body = BrandingInput, responses((status = 200, body = Branding), (status = 400, body = String), (status = 401), (status = 403), (status = 413), (status = 415), (status = 422), (status = 429), (status = 500)))]
pub(crate) async fn put_branding(
    State(state): State<AppState>,
    guard: Guard<SettingsManage>,
    Json(input): Json<BrandingInput>,
) -> Result<Response, SettingsError> {
    validate_colors(&input)?;
    let has_images = input.logo_base64.as_deref().is_some_and(|s| !s.is_empty())
        || input.favicon_base64.as_deref().is_some_and(|s| !s.is_empty());
    let logo_update = input.logo_base64.is_some();
    let favicon_update = input.favicon_base64.is_some();
    let (logo, favicon) = if has_images {
        let Ok(permit) = DECODERS.try_acquire() else {
            return Ok(
                (StatusCode::TOO_MANY_REQUESTS, "image processing busy; retry").into_response()
            );
        };
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let process =
                |value: Option<String>, favicon| -> Result<Option<Vec<u8>>, SettingsError> {
                    value.filter(|s| !s.is_empty()).map(|s| sanitize_image(&s, favicon)).transpose()
                };
            Ok::<_, SettingsError>((
                process(input.logo_base64, false)?,
                process(input.favicon_base64, true)?,
            ))
        })
        .await
        .map_err(|e| SettingsError::Database(e.to_string()))??
    } else {
        (None, None)
    };
    let mut tx = state.pool.begin().await.map_err(|e| SettingsError::Database(e.to_string()))?;
    sqlx::query("update branding set light_primary = $1, dark_primary = $2, version = gen_random_uuid(), logo_png = case when $3 then $4 else logo_png end, favicon_png = case when $5 then $6 else favicon_png end where singleton")
        .bind(input.light_primary).bind(input.dark_primary).bind(logo_update).bind(logo).bind(favicon_update).bind(favicon)
        .execute(&mut *tx).await.map_err(|e| SettingsError::Database(e.to_string()))?;
    insert_audit_event(&mut tx, guard.principal_id, "settings.branding.set", "branding").await?;
    let saved = read_branding(&mut *tx).await?;
    tx.commit().await.map_err(|e| SettingsError::Database(e.to_string()))?;
    Ok(Json(saved).into_response())
}

#[utoipa::path(delete, path = "/api/settings/branding", tag = "settings", security(("session" = [])), responses((status = 200, body = Branding), (status = 401), (status = 403), (status = 500)))]
pub(crate) async fn reset_branding(
    State(state): State<AppState>,
    guard: Guard<SettingsManage>,
) -> Result<Response, SettingsError> {
    let mut tx = state.pool.begin().await.map_err(|e| SettingsError::Database(e.to_string()))?;
    sqlx::query("update branding set light_primary = '#171717', dark_primary = '#ededed', logo_png = null, favicon_png = null, version = gen_random_uuid() where singleton")
        .execute(&mut *tx).await.map_err(|e| SettingsError::Database(e.to_string()))?;
    insert_audit_event(&mut tx, guard.principal_id, "settings.branding.reset", "branding").await?;
    let saved = read_branding(&mut *tx).await?;
    tx.commit().await.map_err(|e| SettingsError::Database(e.to_string()))?;
    Ok(Json(saved).into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn branding_colors_reject_noncanonical_and_low_contrast() {
        for light in ["red", "#fff", "#FFFFFF", "#ffffff", "#707070", "#12345é", "#171717;url(x)"]
        {
            assert!(
                validate_colors(&BrandingInput {
                    light_primary: light.to_owned(),
                    dark_primary: "#ededed".to_owned(),
                    logo_base64: None,
                    favicon_base64: None
                })
                .is_err()
            );
        }
        for dark in ["#000000", "#262626", "#FFFFFF", "url(x)"] {
            assert!(
                validate_colors(&BrandingInput {
                    light_primary: "#171717".to_owned(),
                    dark_primary: dark.to_owned(),
                    logo_base64: None,
                    favicon_base64: None,
                })
                .is_err()
            );
        }
        assert!(
            validate_colors(&BrandingInput {
                light_primary: "#171717".to_owned(),
                dark_primary: "#ededed".to_owned(),
                logo_base64: None,
                favicon_base64: None
            })
            .is_ok()
        );
    }

    #[test]
    fn branding_png_bounds_malformed_active_and_polyglot_rejected() {
        for bytes in
            [b"<svg onload='alert(1)'/>".as_slice(), b"<html>bad</html>", b"\x89PNG\r\n\x1a\n"]
        {
            assert!(sanitize_image(&STANDARD.encode(bytes), false).is_err());
        }
        assert!(sanitize_image(&STANDARD.encode(vec![0; MAX_IMAGE_BYTES + 1]), false).is_err());
        let image = image::DynamicImage::new_rgba8(32, 32);
        let mut bytes = Cursor::new(Vec::new());
        image.write_to(&mut bytes, ImageFormat::Png).unwrap();
        let png = bytes.into_inner();
        assert!(sanitize_image(&STANDARD.encode(&png), false).is_ok());
        let mut polyglot = png.clone();
        polyglot.extend_from_slice(b"<html>bad</html>");
        assert!(sanitize_image(&STANDARD.encode(polyglot), false).is_err());
        let mut enormous = png;
        enormous[16..20].copy_from_slice(&u32::MAX.to_be_bytes());
        assert!(sanitize_image(&STANDARD.encode(enormous), false).is_err());
    }

    #[test]
    fn branding_png_rejects_embedded_text_and_pixel_bombs_before_decode() {
        let mut png = Cursor::new(Vec::new());
        image::DynamicImage::new_rgb8(8, 8).write_to(&mut png, ImageFormat::Png).unwrap();
        let png = png.into_inner();
        // CRC is deliberately irrelevant: the metadata gate runs before decoding.
        for kind in [b"tEXt", b"zTXt", b"iTXt", b"iCCP", b"acTL", b"fcTL", b"fdAT"] {
            let mut metadata = vec![0; 4];
            metadata.extend_from_slice(kind);
            metadata.extend_from_slice(&[0; 4]);
            let mut forbidden = png.clone();
            forbidden.splice(33..33, metadata);
            assert!(png_dimensions(&forbidden).is_err());
        }
        let mut png = png;
        png[16..20].copy_from_slice(&1024_u32.to_be_bytes());
        png[20..24].copy_from_slice(&1024_u32.to_be_bytes());
        assert!(png_dimensions(&png).is_err());
        png[20..24].copy_from_slice(&976_u32.to_be_bytes());
        assert!(png_dimensions(&png).is_ok(), "999424 pixels remain within the pixel limit");
    }
}
