#!/bin/sh
set -eu

# SSL_CERT_FILE replaces the default bundle (including for uv/rustls).
# Extend the consumer's platform roots, rather than trusting only Mailpit.
[ "$#" -eq 2 ] || { echo 'Usage: trust-ca.sh CA_FILE BUNDLE_FILE' >&2; exit 2; }
[ -s /etc/ssl/certs/ca-certificates.crt ] && [ -s "$1" ]
umask 022
cat /etc/ssl/certs/ca-certificates.crt "$1" > "$2"
chmod 644 "$2"
