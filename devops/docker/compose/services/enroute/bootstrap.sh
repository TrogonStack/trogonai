#!/bin/sh
# Provisions what the enroute service needs and a non-root process cannot.
# Runs to completion on every `up`, keeps what already exists, and is a no-op
# once provisioned. Only `docker compose down -v` replaces the key.
#
# Enroute signs every hook request with an Ed25519 key, and the gateway verifies
# it with the public half. The private key goes only to the enroute container;
# the public key goes to the gateway, as the base64 DER form it accepts.
set -eu

SECRETS=/secrets
SIGNING_DIR="$SECRETS/enroute-hooks-signing"
PUBLIC_DIR="$SECRETS/enroute-hooks-public"
DATA_DIR=/enroute-data
ENROUTE_UID=1000

umask 077

mkdir -p "$SIGNING_DIR" "$PUBLIC_DIR"

if [ ! -s "$SIGNING_DIR/signing-key.pem" ]; then
  openssl genpkey -algorithm ED25519 -out "$SIGNING_DIR/signing-key.pem"
  echo "enroute-bootstrap: issued a new hook signing key"
fi
chown "$ENROUTE_UID" "$SIGNING_DIR" "$SIGNING_DIR/signing-key.pem"
chmod 0500 "$SIGNING_DIR"
chmod 0400 "$SIGNING_DIR/signing-key.pem"

openssl pkey -in "$SIGNING_DIR/signing-key.pem" -pubout -outform DER | base64 | tr -d '\n' > "$PUBLIC_DIR/public-key.b64"
chmod 0755 "$PUBLIC_DIR"
chmod 0444 "$PUBLIC_DIR/public-key.b64"

# The image's data directory belongs to root, and enroute does not run as root.
chown "$ENROUTE_UID" "$DATA_DIR"

echo "enroute-bootstrap: ready"
