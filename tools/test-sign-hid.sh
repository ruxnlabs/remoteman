#!/bin/sh
# Usage: tools/test-sign-hid.sh VALIDATED_PACKAGE_DIR NEW_TEST_DIR
# One local Authenticode test. No network timestamp, trust-store changes or key export.
set -eu
umask 077
if [ "$#" -ne 2 ]; then
    echo "Usage: $0 VALIDATED_PACKAGE_DIR NEW_TEST_DIR" >&2
    exit 64
fi
package=$(cd "$1" && pwd -P)
name=RemotemanHidLab
for ext in inf sys cat; do
    test -s "$package/$name.$ext" || { echo "Missing $name.$ext" >&2; exit 1; }
done
for exe in openssl osslsigncode python3; do
    command -v "$exe" >/dev/null || { echo "Missing tool: $exe" >&2; exit 1; }
done
# Inf2Cat writes a SHA-256 member digest for the exact stamped INF bytes.
# This preflight cannot establish Windows catalog policy or trust.
python3 -IB - "$package/$name" <<'PY'
from hashlib import sha256
from pathlib import Path
import sys
inf, cat = (Path(sys.argv[1] + ext).read_bytes() for ext in (".inf", ".cat"))
if sha256(inf).digest() not in cat:
    sys.exit("INF digest missing from catalog")
PY
mkdir "$2"
out=$(cd "$2" && pwd -P)
work=$(mktemp -d)
trap 'rm -f "$work/key.pem"; rmdir "$work"' EXIT
trap 'exit 1' HUP INT TERM
cert="$out/lab-only.pem"
openssl req -new -x509 -newkey rsa:3072 -nodes -days 7 -sha256 \
    -subj '/CN=Remoteman HID Lab - offline test only' \
    -addext 'basicConstraints=critical,CA:FALSE' \
    -addext 'keyUsage=critical,digitalSignature' \
    -addext 'extendedKeyUsage=codeSigning' \
    -keyout "$work/key.pem" -out "$cert"
for ext in sys cat; do
    osslsigncode sign -h sha256 -certs "$cert" -key "$work/key.pem" \
        -in "$package/$name.$ext" -out "$out/$name.$ext"
done
rm -f "$work/key.pem"
cp "$package/$name.inf" "$out/"
fingerprint=$(openssl x509 -in "$cert" -noout -fingerprint -sha256 | cut -d= -f2 | tr -d :)
verify_test_signature() {
    osslsigncode verify -CAfile "$cert" -require-leaf-hash "sha256:$fingerprint" "$@"
}
verify_test_signature -in "$out/$name.sys"
verify_test_signature -in "$out/$name.cat"
verify_test_signature -catalog "$out/$name.cat" -in "$out/$name.sys"
echo "Local test signatures verified against the temporary certificate only."
