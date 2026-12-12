"""Create private keys for a new Compose installation without replacing existing keys."""

from __future__ import annotations

import argparse
import base64
import os
import secrets
from pathlib import Path


def write_environment(path: Path) -> None:
    values = {
        "POSTGRES_PASSWORD": secrets.token_hex(32),
        "URM_SESSION_SECRET": secrets.token_hex(32),
        "URM_MASTER_KEY_V1": base64.b64encode(secrets.token_bytes(32)).decode("ascii"),
        "URM_INTERNAL_WORKER_TOKEN": secrets.token_hex(32),
    }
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
    args = parser.parse_args()
    try:
        write_environment(args.path)
    except FileExistsError:
        parser.exit(1, "Refusing to replace an existing environment file or symlink.\n")
    except OSError:
        parser.exit(1, "Could not create the private environment file.\n")
    print("Created private environment file. No existing installation was changed.")


if __name__ == "__main__":
    main()
