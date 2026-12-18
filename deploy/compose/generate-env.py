"""Create private keys for a new Compose installation without replacing existing keys."""

from __future__ import annotations

import argparse
import base64
import os
import secrets
from pathlib import Path


def write_environment(
    path: Path,
    *,
    local_admin: bool = False,
    admin_user: str = "admin",
    extra_values: dict[str, str] | None = None,
) -> None:
    values: dict[str, str] = {
        "POSTGRES_PASSWORD": secrets.token_hex(32),
        "URM_SESSION_SECRET": secrets.token_hex(32),
        "URM_MASTER_KEY_V1": base64.b64encode(secrets.token_bytes(32)).decode("ascii"),
        "URM_INTERNAL_WORKER_TOKEN": secrets.token_hex(32),
    }
    if local_admin:
        values["URM_LOCAL_ADMIN_USERNAME"] = admin_user
        values["URM_LOCAL_ADMIN_PASSWORD"] = secrets.token_urlsafe(24)
    if extra_values:
        for key, value in extra_values.items():
            if value:
                values[key] = value
    # O_EXCL also refuses existing symlinks. Never replace configuration used to
    # decrypt an installation's stored secrets, even when its target is absent.
    descriptor = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    with os.fdopen(descriptor, "w", encoding="ascii") as stream:
        stream.write("# Private configuration for one new URM installation. Keep a backup.\n")
        for key, value in values.items():
            stream.write(f"{key}={value}\n")
        stream.flush()
        os.fsync(stream.fileno())


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("path", type=Path, help="Private environment file to create exclusively")
    parser.add_argument(
        "--local-admin",
        action="store_true",
        help="Generate initial local administrator credentials in the private environment file",
    )
    parser.add_argument("--admin-user", default="admin", help="Initial local admin username")
    parser.add_argument("--port", default="", help="Host HTTP port override (API_HOST_PORT)")
    parser.add_argument(
        "--session-cookie-secure",
        default="",
        help="Explicit URM_SESSION_COOKIE_SECURE value (true/false)",
    )
    parser.add_argument("--oidc-issuer", default="", help="OIDC issuer URL")
    parser.add_argument("--oidc-client-id", default="", help="OIDC client ID")
    parser.add_argument("--oidc-client-secret", default="", help="OIDC client secret")
    parser.add_argument("--oidc-redirect-uri", default="", help="OIDC callback URI")
    parser.add_argument("--oidc-scopes", default="", help="Comma/space separated OIDC scopes")
    parser.add_argument("--oidc-groups-claim", default="", help="OIDC groups claim path")
    parser.add_argument(
        "--oidc-display-name-claim",
        default="",
        help="OIDC display name claim path",
    )
    parser.add_argument(
        "--trusted-proxies",
        default="",
        help="Comma-separated trusted reverse proxy CIDRs",
    )
    args = parser.parse_args()
    extra_values = {
        "API_HOST_PORT": args.port,
        "URM_SESSION_COOKIE_SECURE": args.session_cookie_secure,
        "URM_OIDC_ISSUER": args.oidc_issuer,
        "URM_OIDC_CLIENT_ID": args.oidc_client_id,
        "URM_OIDC_CLIENT_SECRET": args.oidc_client_secret,
        "URM_OIDC_REDIRECT_URI": args.oidc_redirect_uri,
        "URM_OIDC_SCOPES": args.oidc_scopes,
        "URM_OIDC_GROUPS_CLAIM": args.oidc_groups_claim,
        "URM_OIDC_DISPLAY_NAME_CLAIM": args.oidc_display_name_claim,
        "URM_TRUSTED_PROXY_CIDRS": args.trusted_proxies,
    }
    try:
        write_environment(
            args.path,
            local_admin=args.local_admin,
            admin_user=args.admin_user,
            extra_values=extra_values,
        )
    except FileExistsError:
        parser.exit(1, "Refusing to replace an existing environment file or symlink.\n")
    except OSError:
        parser.exit(1, "Could not create the private environment file.\n")
    print("Created private environment file. No existing installation was changed.")


if __name__ == "__main__":
    main()
