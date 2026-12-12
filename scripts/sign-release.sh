#!/bin/sh
# Sign a release's files, so that a host's updater takes them (crates/remoteman-update/src/
# lib.rs, `signed`): beside each NAME.sha256 goes NAME.sha256.sig, the Ed25519 signature of
# the .sha256 file as it is, in base64. The .sha256 names the file, so what is signed is the
# file's SHA-256 and its name, and with it the version.
#
#   scripts/sign-release.sh new KEY.pem            make the key (once; keep it off the web server)
#   scripts/sign-release.sh public KEY.pem         its public half, for RELEASE_KEY there
#   scripts/sign-release.sh sign KEY.pem FILE...   write FILE.sha256 if it is missing, and
#                                                  FILE.sha256.sig, then check the signature
#
# For public and sign, KEY.pem may be -: the key's PEM is then read from standard input, held in
# this shell only and never written to a file, so it can come straight from a password manager:
#   op read 'op://VAULT/ITEM/FIELD' | scripts/sign-release.sh sign - FILE...
# Needs OpenSSL 3 (for -rawin).
set -eu
what=${1:-}
key=${2:-}
[ -n "$what" ] && [ -n "$key" ] || { sed -n '2,16p' "$0" | sed 's/^# \{0,1\}//'; exit 1; }
pem=
if [ "$key" = - ] && [ "$what" != new ]; then
    pem=$(cat)
    [ -n "$pem" ] || { echo "no key came on standard input"; exit 1; }
fi
# openssl, with the key as its named option: from the file, or from this shell's copy.
with_key() {
    option=$1
    shift
    if [ "$key" = - ]; then printf '%s\n' "$pem" | "$@" "$option" /dev/stdin; else "$@" "$option" "$key"; fi
}
case "$what" in
new)
    [ ! -e "$key" ] || { echo "$key is there already"; exit 1; }
    (umask 077 && openssl genpkey -algorithm ed25519 -out "$key")
    echo "made $key; its public half, for RELEASE_KEY:"
    openssl pkey -in "$key" -pubout -outform DER | tail -c 32 | base64
    ;;
public)
    with_key -in openssl pkey -pubout -outform DER | tail -c 32 | base64
    ;;
sign)
    shift 2
    [ $# -gt 0 ] || { echo "sign KEY.pem FILE..."; exit 1; }
    pub=$(mktemp)
    trap 'rm -f "$pub"' EXIT
    with_key -in openssl pkey -pubout -out "$pub"
    for file in "$@"; do
        dir=$(dirname "$file")
        name=$(basename "$file")
        # As sha256sum writes it and the updater reads it: "<hex>  <name>".
        [ -e "$file.sha256" ] || (cd "$dir" && sha256sum "$name" > "$name.sha256")
        (cd "$dir" && sha256sum -c --quiet "$name.sha256")
        with_key -inkey openssl pkeyutl -sign -rawin -in "$file.sha256" | base64 -w0 > "$file.sha256.sig"
        base64 -d "$file.sha256.sig" > "$pub.sig"
        openssl pkeyutl -verify -pubin -inkey "$pub" -rawin -in "$file.sha256" -sigfile "$pub.sig" >/dev/null
        rm -f "$pub.sig"
        echo "signed $file.sha256"
    done
    ;;
*)
    sed -n '2,16p' "$0" | sed 's/^# \{0,1\}//'
    exit 1
    ;;
esac
