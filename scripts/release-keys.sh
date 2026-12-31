#!/bin/bash
# The keys of one edition, the one of client/scripts/brand.sh, in the login keychain of the Mac that signs:
#   release-keys.sh new <backup>         once: the update key and, without BRAND_MAC_IDENTITY, a certificate for macOS
#   release-keys.sh restore [<backup>]   on another Mac; without a file it asks for the last line of the key file
#   release-keys.sh backup <file>        one more copy of the update key
#   release-keys.sh sign <folder>        client/scripts/sign-feed.sh with the update key
# macOS asks at each reading of the update key: Allow. "Always Allow" would let every program of yours read it.
set -euo pipefail
command="${1:-}" file="${2:-}"
[ -z "$file" ] || [[ "$file" == /* ]] || file="$PWD/$file"
cd "$(dirname "$0")/.."
. client/scripts/brand.sh
umask 077
keychain="${UPDATE_KEYCHAIN:-$HOME/Library/Keychains/login.keychain-db}"
account="${BRAND_SERVER:-$BRAND_ID}" item="$BRAND_NAME update key" certificate="$BRAND_NAME Release"
password=
work="$(mktemp -d)"
trap 'rm -rf "${work:?}"' EXIT

stop() { echo "$1" >&2; exit 1; }

ask() { # <prompt>; into $answer, from the terminal or one line of the standard input
    [ ! -t 0 ] || printf %s "$1" >&2
    IFS= read -rs answer || true
    [ ! -t 0 ] || echo >&2
    [ -n "$answer" ] || stop "nothing given"
}
new_password() {
    ask "Password of the copy, 10 characters or more: "
    password="$answer"
    [ "${#password}" -ge 10 ] || stop "at least 10 characters"
    ask "Again: "
    [ "$password" = "$answer" ] || stop "not the same"
}
# By a pipe only: the arguments and the environment of a program can be read by others.
told() { printf '%s\n' "$password" "$password"; }

there() { security find-generic-password -a "$account" -s "$item" "$keychain" >/dev/null 2>&1; }
has_certificate() { security find-identity -p codesigning "$keychain" | grep -F "\"$certificate\"" >/dev/null; }

use() { # <last line of a key file>: into $work/update.key, its public half into $public
    printf 'untrusted comment: secret key\n%s\n' "$1" >"$work/update.key"
    rm -f "$work/update.pub"
    minisign -R -s "$work/update.key" -p "$work/update.pub" >/dev/null </dev/null || stop "the key is damaged"
    public="$(tail -1 "$work/update.pub")"
    [ -z "$BRAND_UPDATE_KEY" ] || [ "$public" = "$BRAND_UPDATE_KEY" ] || stop "this is not the key of BRAND_UPDATE_KEY"
}
take() {
    local secret
    echo "If macOS asks for \"$item\": Allow, never Always Allow" >&2
    secret="$(security find-generic-password -a "$account" -s "$item" -w "$keychain")" || stop "\"$item\" was not read from $keychain"
    use "$secret"
}
store() {
    brand_security add-generic-password -a "$account" -s "$item" -T "" -w "$(tail -1 "$work/update.key")" "$keychain" >&2 || true
    there || stop "\"$item\" did not get into $keychain"
}

copy() { # <file>
    cp "$work/update.key" "$work/copy"
    told | minisign -C -s "$work/copy" >/dev/null 2>&1 || stop "minisign made no copy"
    cp "$work/copy" "$1"
}

new() {
    [ -z "$BRAND_UPDATE_KEY" ] || stop "there is a BRAND_UPDATE_KEY already: restore"
    [ ! -e "$file" ] || stop "$file is there already"
    ! there || stop "\"$item\" is in $keychain already"
    [ -n "$BRAND_MAC_IDENTITY" ] || ! has_certificate || stop "\"$certificate\" is in $keychain already"
    new_password
    # Ed25519, the only kind the applications check.
    minisign -G -E -W -p "$work/update.pub" -s "$work/update.key" >/dev/null || stop "minisign 2 is needed: brew upgrade minisign"
    copy "$file"
    if [ -z "$BRAND_MAC_IDENTITY" ]; then
        # Thirty years: with another certificate every user would be asked for the screen again.
        /usr/bin/openssl req -x509 -newkey rsa:3072 -keyout "$work/key.pem" -passout fd:3 -out "$work/certificate.pem" \
            -days 10950 -subj "/CN=$certificate" -addext basicConstraints=critical,CA:false \
            -addext keyUsage=critical,digitalSignature -addext extendedKeyUsage=critical,codeSigning 3< <(told) 2>/dev/null
        /usr/bin/openssl pkcs12 -export -inkey "$work/key.pem" -passin fd:3 -in "$work/certificate.pem" \
            -name "$certificate" -out "$work/new.p12" -passout fd:4 3< <(told) 4< <(told)
        { echo certificate; base64 -i "$work/new.p12"; } >>"$file"
    fi
    restore
    echo "Put $file on another disk and its password into your password manager: with one lost there are no more updates."
}

restore() {
    local line
    ! there || stop "\"$item\" is in $keychain already"
    if [ -n "$file" ]; then
        line="$(tr -d ' \r' <"$file" | grep -m1 -E '^RW[A-Za-z0-9+/=]{200,}$')" || stop "no update key in $file"
        sed '1,/^certificate$/d' "$file" | base64 -D >"$work/certificate.p12"
    else
        ask "The last line of the key file: "
        line="$(tr -d ' \r' <<<"$answer")"
        [[ "$line" =~ ^RW[A-Za-z0-9+/=]{200,}$ ]] || stop "this is not the last line of a key file"
    fi
    printf 'untrusted comment: secret key\n%s\n' "$line" >"$work/update.key"
    # So starts one with a password.
    if [[ "$line" == RWRTY0Iy* ]]; then
        [ -n "$password" ] || { ask "Password of the copy: "; password="$answer"; }
        told | minisign -C -W -s "$work/update.key" >/dev/null 2>&1 || stop "not the password"
    fi
    use "$(tail -1 "$work/update.key")"
    if [ -s "$work/certificate.p12" ] && ! has_certificate; then
        brand_security import "$work/certificate.p12" -k "$keychain" -P "$password" -T /usr/bin/codesign >/dev/null || true
        has_certificate || stop "\"$certificate\" did not get into $keychain"
        echo "The password of $keychain, so that codesign may use the certificate:" >&2
        security set-key-partition-list -S apple-tool:,apple: -s -l "$certificate" "$keychain" >/dev/null ||
            echo "not set: macOS will ask at a release whether codesign may use it" >&2
    fi
    store
    echo "stored     $keychain"
    [ -z "$BRAND_UPDATE_KEY" ] || return 0
    if [ -n "$brand_file" ]; then
        echo "For $brand_file, beside BRAND_UPDATES: BRAND_UPDATE_KEY=$public"
    else
        printf '%s\n' BRAND_UPDATES=https://github.com/zudl/PaperShot/releases/latest/download "BRAND_UPDATE_KEY=$public" \
            >>client/brand/neutral.env
        echo "changed    client/brand/neutral.env, to be committed"
    fi
}

if ! command -v minisign >/dev/null; then
    echo "minisign is missing, installing it: brew install minisign" >&2
    brew install minisign >&2 || stop "minisign was not installed"
fi
case "$#:$command" in
    2:new) new ;;
    1:restore | 2:restore) restore ;;
    2:backup)
        [ ! -e "$file" ] || stop "$file is there already"
        new_password
        take
        copy "$file"
        echo "copy       $file, the update key without a certificate"
        ;;
    1:check) there || stop "no \"$item\" in $keychain: scripts/release-keys.sh" ;;
    2:sign)
        take
        client/scripts/sign-feed.sh "$file" "$work/update.key"
        ;;
    *) sed -n '2,7p' "$0"; exit 2 ;;
esac
