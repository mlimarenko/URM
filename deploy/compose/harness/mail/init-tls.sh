#!/bin/sh
set -eu

# Only the public CA is shared with clients. Keys never enter the checkout.
umask 077
mkdir -p /mailpit-private /mailpit-ca
chmod 700 /mailpit-private
chmod 755 /mailpit-ca
if [ -s /mailpit-private/server.pem ] && [ -s /mailpit-private/server-key.pem ] && [ -s /mailpit-ca/ca.pem ]; then
  openssl verify -CAfile /mailpit-ca/ca.pem /mailpit-private/server.pem
  sh /harness/mail/trust-ca.sh /mailpit-ca/ca.pem /mailpit-ca/ca-bundle.pem
  exit 0
fi

openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes -days 365 \
  -subj '/CN=URM isolated Mailpit CA' \
  -addext 'basicConstraints=critical,CA:TRUE' -addext 'keyUsage=critical,keyCertSign,cRLSign' \
  -keyout /tmp/mailpit-ca-key.pem -out /mailpit-ca/ca.pem
openssl req -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes \
  -subj '/CN=mailpit' -keyout /mailpit-private/server-key.pem -out /tmp/mailpit-server.csr
printf '%s\n' 'basicConstraints=critical,CA:FALSE' 'keyUsage=critical,digitalSignature' \
  'extendedKeyUsage=serverAuth' 'subjectAltName=DNS:mailpit,DNS:localhost,IP:127.0.0.1' \
  > /tmp/mailpit-server.ext
openssl x509 -req -in /tmp/mailpit-server.csr -CA /mailpit-ca/ca.pem \
  -CAkey /tmp/mailpit-ca-key.pem -set_serial 1 -days 365 \
  -extfile /tmp/mailpit-server.ext -out /mailpit-private/server.pem
chmod 600 /mailpit-private/server-key.pem /mailpit-private/server.pem
chmod 644 /mailpit-ca/ca.pem
openssl verify -CAfile /mailpit-ca/ca.pem /mailpit-private/server.pem
sh /harness/mail/trust-ca.sh /mailpit-ca/ca.pem /mailpit-ca/ca-bundle.pem
