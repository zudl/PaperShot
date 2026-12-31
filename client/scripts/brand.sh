# Another Rust earlier in PATH ignores rust-toolchain.toml and lacks its targets.
export PATH="$HOME/.cargo/bin:$PATH"
brand_client="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
brand_fields=(BRAND_NAME BRAND_ID BRAND_SERVER BRAND_FOLDER
    BRAND_UPDATES BRAND_UPDATE_KEY
    BRAND_LINUX_ICON
    BRAND_MAC_ICON BRAND_MAC_IDENTITY BRAND_MAC_KEYCHAIN BRAND_MAC_KEYCHAIN_PASSWORD_FILE
    BRAND_WINDOWS_ICON BRAND_WINDOWS_CERTIFICATE BRAND_WINDOWS_TIMESTAMP)

brand_wrong() { # <field> <why>
    echo "$1: $2${brand_file:+ ($brand_file)}" >&2
    exit 2
}

brand_read() { # <file>
    local line key value seen=" "
    while IFS= read -r line || [ -n "$line" ]; do
        line="${line%$'\r'}"
        [[ "$line" =~ ^[[:space:]]*(#.*)?$ ]] && continue
        [[ "$line" =~ ^[[:space:]]*([A-Za-z_0-9]+)[[:space:]]*=[[:space:]]*(.*)$ ]] || brand_wrong "$line" "not KEY=value"
        key="${BASH_REMATCH[1]}" value="${BASH_REMATCH[2]}"
        value="${value%"${value##*[![:space:]]}"}"
        if [ "$key" = BRAND_VENDOR ]; then
            echo "BRAND_VENDOR is not used any more: files carry BRAND_NAME ($1)" >&2
            continue
        fi
        [[ " ${brand_fields[*]} " == *" $key "* ]] || brand_wrong "$key" "there is no such field"
        [[ "$seen" != *" $key "* ]] || brand_wrong "$key" "set twice"
        seen+="$key "
        [[ "$value" != \"* && "$value" != \'* ]] || brand_wrong "$key" "write it without quotes"
        printf -v "$key" %s "$value"
    done <"$1"
}

brand_path() { # <field> [first four bytes in hexadecimal]
    local path="${!1}"
    [ -n "$path" ] || return 0
    case "$path" in
        "~/"*) path="$HOME/${path#"~/"}" ;;
        /* | [A-Za-z]:*) ;;
        *) path="$(cd "$(dirname "$brand_file")" && pwd)/$path" ;;
    esac
    [ -f "$path" ] || brand_wrong "$1" "no file $path"
    [ -z "${2:-}" ] || [ "$(head -c 4 "$path" | od -An -tx1 | tr -d ' \n')" = "$2" ] || brand_wrong "$1" "$path is not such an icon"
    printf -v "$1" %s "$path"
}

# What is left in the shell must not get into a build.
unset "${brand_fields[@]}"
brand_file= brand_preset=
brand_read "$brand_client/brand/neutral.env"
brand_neutral_id="$BRAND_ID" brand_neutral_folder="$BRAND_FOLDER"
if [ -n "${BRANDING:-}" ]; then
    brand_file="$BRANDING"
    [ -f "$brand_file" ] || brand_wrong BRANDING "no such file"
elif [ -f "$brand_client/branding.env" ]; then
    brand_file="$brand_client/branding.env"
fi
if [ -n "$brand_file" ]; then
    unset "${brand_fields[@]}"
    brand_read "$brand_file"
    if [ -z "${BRAND_NAME:-}${BRAND_ID:-}" ]; then
        # A preset: the neutral build with a server. Its updates are neutral ones and would take away anything else.
        brand_preset=1
        [ -n "${BRAND_SERVER:-}" ] || brand_wrong BRAND_SERVER "required without BRAND_NAME and BRAND_ID"
        for field in BRAND_FOLDER BRAND_UPDATES BRAND_UPDATE_KEY BRAND_LINUX_ICON BRAND_MAC_ICON BRAND_WINDOWS_ICON; do
            [ -z "${!field:-}" ] || brand_wrong "$field" "only with BRAND_NAME and BRAND_ID of your own"
        done
        brand_read "$brand_client/brand/neutral.env"
    else
        [ -n "${BRAND_NAME:-}" ] || brand_wrong BRAND_NAME "required with BRAND_ID"
        [ -n "${BRAND_ID:-}" ] || brand_wrong BRAND_ID "required with BRAND_NAME"
        [ "$BRAND_ID" != "$brand_neutral_id" ] || brand_wrong BRAND_ID "this one is of the neutral build: for a preset leave out BRAND_NAME and BRAND_ID"
    fi
fi
for field in "${brand_fields[@]}"; do printf -v "$field" %s "${!field:-}"; done
unset field

# A name also becomes the name of files on both systems.
brand_unfit='[][:cntrl:]/\:*?"<>|&%$`[]'
if [ "${#BRAND_NAME}" -gt 30 ] || [[ "$BRAND_NAME" =~ $brand_unfit ]] || [[ "$BRAND_NAME" == [.-]* || "$BRAND_NAME" == *. ]]; then
    brand_wrong BRAND_NAME "up to 30 characters, none of / \\ : * ? \" < > | & % \$ \` [ ], no . or - at the start, no . at the end"
fi
[[ "$BRAND_ID" =~ ^[a-z0-9-]+(\.[a-z0-9-]+)+$ && "${#BRAND_ID}" -le 100 ]] ||
    brand_wrong BRAND_ID "like com.example.shot: small letters, digits, - and dots"
# The form the applications compare with: core/src/upload/server.rs, address().
brand_label="[a-z0-9]([a-z0-9-]*[a-z0-9])?"
[[ -z "$BRAND_SERVER" || "$BRAND_SERVER" =~ ^https://$brand_label(\.$brand_label)*(:[1-9][0-9]{0,4})?$ && "$BRAND_SERVER" != *:443 ]] ||
    brand_wrong BRAND_SERVER "like https://shots.example.com: https, small letters, no path, no / at the end"
[[ ! "$BRAND_SERVER" =~ :([0-9]+)$ || "${BASH_REMATCH[1]}" -le 65535 ]] || brand_wrong BRAND_SERVER "the port is a number from 1 to 65535"
[[ -z "$BRAND_UPDATES" || "$BRAND_UPDATES" =~ ^https://$brand_label(\.$brand_label)*(:[1-9][0-9]{0,4})?(/[A-Za-z0-9._~-]+)*$ ]] ||
    brand_wrong BRAND_UPDATES "like https://shots.example.com/updates: https, no / at the end"
[[ -z "$BRAND_UPDATE_KEY" || "$BRAND_UPDATE_KEY" =~ ^RW[A-Za-z0-9+/]{54}$ ]] ||
    brand_wrong BRAND_UPDATE_KEY "the second line of the .pub file of minisign"
[ -z "$BRAND_UPDATES" ] || [ -n "$BRAND_UPDATE_KEY" ] || brand_wrong BRAND_UPDATE_KEY "required with BRAND_UPDATES"
[ -z "$BRAND_UPDATE_KEY" ] || [ -n "$BRAND_UPDATES" ] || brand_wrong BRAND_UPDATES "required with BRAND_UPDATE_KEY"
brand_fit='^[A-Za-z0-9]([A-Za-z0-9 ._-]*[A-Za-z0-9_-])?$'
# The disks of both systems do not tell large letters from small ones.
brand_small() { tr A-Z a-z <<<"$1"; }
[[ -z "$BRAND_FOLDER" || "$BRAND_FOLDER" =~ $brand_fit ]] ||
    brand_wrong BRAND_FOLDER "the name of one folder: letters, digits, spaces and . _ -"
[ "$BRAND_ID" = "$brand_neutral_id" ] || [ "$(brand_small "$BRAND_FOLDER")" != "$(brand_small "$brand_neutral_folder")" ] ||
    brand_wrong BRAND_FOLDER "this one is of the neutral build"
if [ "$(uname)" = Darwin ]; then
    brand_path BRAND_MAC_ICON 69636e73
    brand_path BRAND_MAC_KEYCHAIN
    brand_path BRAND_MAC_KEYCHAIN_PASSWORD_FILE
    [ -z "$BRAND_MAC_KEYCHAIN" ] || [ -n "$BRAND_MAC_IDENTITY" ] || brand_wrong BRAND_MAC_IDENTITY "required with BRAND_MAC_KEYCHAIN"
    [ -z "$BRAND_MAC_KEYCHAIN_PASSWORD_FILE" ] || [ -n "$BRAND_MAC_KEYCHAIN" ] || brand_wrong BRAND_MAC_KEYCHAIN "required with BRAND_MAC_KEYCHAIN_PASSWORD_FILE"
elif [ "$(uname)" = Linux ]; then
    brand_path BRAND_LINUX_ICON
    [[ -z "$BRAND_LINUX_ICON" || "$BRAND_LINUX_ICON" == *.svg ]] || brand_wrong BRAND_LINUX_ICON "an .svg file"
else
    brand_path BRAND_WINDOWS_ICON 00000100
    [ -z "$BRAND_WINDOWS_ICON" ] || BRAND_WINDOWS_ICON="$(cygpath -w "$BRAND_WINDOWS_ICON")"
    BRAND_WINDOWS_CERTIFICATE="${BRAND_WINDOWS_CERTIFICATE// /}"
    [[ -z "$BRAND_WINDOWS_CERTIFICATE" || "$BRAND_WINDOWS_CERTIFICATE" =~ ^[0-9A-Fa-f]{40}$ ]] ||
        brand_wrong BRAND_WINDOWS_CERTIFICATE "a thumbprint of 40 hexadecimal digits"
    [[ -z "$BRAND_WINDOWS_TIMESTAMP" || "$BRAND_WINDOWS_TIMESTAMP" =~ ^https?://[^[:space:]]+$ ]] ||
        brand_wrong BRAND_WINDOWS_TIMESTAMP "an address like http://timestamp.example.com"
    [ -z "$BRAND_WINDOWS_TIMESTAMP" ] || [ -n "$BRAND_WINDOWS_CERTIFICATE" ] || brand_wrong BRAND_WINDOWS_CERTIFICATE "required with BRAND_WINDOWS_TIMESTAMP"
fi
BRAND_FOLDER="${BRAND_FOLDER:-$BRAND_ID}"
export BRAND_NAME BRAND_ID BRAND_SERVER BRAND_FOLDER BRAND_WINDOWS_ICON BRAND_UPDATES BRAND_UPDATE_KEY

# In the names of files. A preset must not be taken for a release: both can lie in one folder of a server.
brand_title() { echo "${BRAND_NAME// /-}${brand_preset:+-preset}-$brand_version"; }

brand_version="$(sed -n '/^\[workspace.package\]/,/^\[/s/^version *= *"\(.*\)"/\1/p' "$brand_client/Cargo.toml")"

# Without the folders of this machine in the binaries: panics carry the paths of the sources.
brand_flags() { # [flag ...]
    local home="$HOME" client="$brand_client" flags
    [ "$(uname)" = Darwin ] || [ "$(uname)" = Linux ] || { home="$(cygpath -w "$home")"; client="$(cygpath -w "$client")"; }
    flags="--remap-path-prefix=$home=~"$'\x1f'"--remap-path-prefix=$client=client"
    [ $# -eq 0 ] || flags+="$(printf '\x1f%s' "$@")"
    export CARGO_ENCODED_RUSTFLAGS="$flags"
}

# The icon of the application, group 1, out of compiled resources.
brand_ico() { # <.res file>
    perl -e '
        undef $/; binmode STDIN; binmode STDOUT; my ($all, $at, $group, %image) = (scalar <STDIN>, 0);
        while ($at < length $all) {
            my ($size, $header) = unpack "V2", substr $all, $at;
            my ($kind, $id) = unpack "x10 v x2 v", substr $all, $at;
            my $data = substr $all, $at + $header, $size;
            $group = $data if $kind == 14 && $id == 1;
            $image{$id} = $data if $kind == 3;
            $at += ($header + $size + 3) & ~3;
        }
        my $count = unpack "x4 v", $group;
        my ($start, $entries, $images) = (6 + 16 * $count, "", "");
        for (0 .. $count - 1) {
            my ($about, $id) = unpack "a12 v", substr $group, 6 + 14 * $_, 14;
            $entries .= $about . pack "V", $start + length $images;
            $images .= $image{$id};
        }
        print substr($group, 0, 6), $entries, $images;
    ' <"$1"
}

# Fails on any of the Perl patterns, large letters or small, also in UTF-16. The words of `allowed`, a line each, do not count.
brand_holds_none() { # <file of patterns, a line each> <allowed> <file or folder ...>
    local patterns="$1" allowed="$2"; shift 2
    find "$@" -type f -print0 | ALLOWED="$allowed" PATTERNS="$patterns" perl -0ne '
        BEGIN {
            open my $list, "<", $ENV{PATTERNS} or die "$ENV{PATTERNS}: $!\n";
            local $/ = "\n"; chomp(my @words = grep /\S/, <$list>); s/\r$// for @words;
            $word = join "|", @words; $word = qr/$word/i;
            @allowed = grep length, split /\n/, $ENV{ALLOWED};
        }
        chomp; my $name = $_;
        open my $file, "<:raw", $name or die "$name: $!\n";
        my $bytes = do { local $/; <$file> } // "";
        (my $narrow = $bytes) =~ tr/\0//d;
        for my $text ($bytes, $narrow) {
            for my $ours (@allowed) { $text =~ s/\Q$ours\E/\n/gi }
            $found{"$name: $&\n"} = 1 while $text =~ /$word/g;
        }
        END { print STDERR sort keys %found; $? ||= 1 if %found }'
}

# BRAND_PRIVATE: a file of names that must not get out. Only its owner has it; without it nothing is looked for.
brand_private() { # <file or folder ...>
    [ -n "${BRAND_PRIVATE:-}" ] || return 0
    brand_holds_none "$BRAND_PRIVATE" "$BRAND_SERVER" "$@" ||
        { echo "private names, see above" >&2; exit 1; }
}

brand_packed() { # <.deb ...>: brand_private of what is in them
    local package inside
    for package in "$@"; do
        inside="$(mktemp -d)"
        tar -xOf "$package" data.tar.xz | tar -xf - -C "$inside"
        brand_private "$inside"
        rm -rf "${inside:?}"
    done
}

brand_check() { # <binary>
    local user folders
    user="$(basename "$HOME")"
    folders="$(mktemp)"
    printf '%s\n' '/(Users|home)/[\w.-]+/' '[A-Z]:[\\/]Users[\\/][\w.-]+[\\/]' >"$folders"
    perl -e 'print quotemeta, "\n" for @ARGV' -- "$HOME/" "$brand_client" "$user/.cargo" "$user\\.cargo" >>"$folders"
    if ! brand_holds_none "$folders" "" "$1"; then
        rm "$folders"
        echo "folders of this machine are in $1" >&2
        exit 1
    fi
    rm "$folders"
    brand_private "$1"
    if [ -n "$BRAND_SERVER" ] && ! grep -a -q -F -e "$BRAND_SERVER" "$1"; then
        echo "$BRAND_SERVER is not in $1" >&2
        exit 1
    fi
}

# `security` with a password: the arguments of a process are for everybody to see, its input is not.
brand_security() { # <command> <argument ...>
    local argument line=
    for argument in "$@"; do
        argument="${argument//\\/\\\\}"
        line+=" \"${argument//\"/\\\"}\""
    done
    printf '%s\n' "$line" | security -i
}

brand_mac_identity() {
    local found
    identity=- signature="ad hoc" sign=(--timestamp=none)
    if [ -n "$BRAND_MAC_IDENTITY" ]; then
        if [ -n "$BRAND_MAC_KEYCHAIN_PASSWORD_FILE" ]; then
            brand_security unlock-keychain -p "$(<"$BRAND_MAC_KEYCHAIN_PASSWORD_FILE")" "$BRAND_MAC_KEYCHAIN" ||
                brand_wrong BRAND_MAC_KEYCHAIN_PASSWORD_FILE "does not open $BRAND_MAC_KEYCHAIN"
        fi
        found="$(security find-identity -p codesigning ${BRAND_MAC_KEYCHAIN:+"$BRAND_MAC_KEYCHAIN"} |
            sed -n 's/^ *[0-9]*) \([0-9A-F]\{40\}\) "\(.*\)".*/\1 \2/p' | sort -u |
            WANTED="$BRAND_MAC_IDENTITY" awk '{ name = substr($0, 42) } name == ENVIRON["WANTED"] || $1 == toupper(ENVIRON["WANTED"])')"
        [ -n "$found" ] || brand_wrong BRAND_MAC_IDENTITY "no such code signing certificate"
        [ "$(wc -l <<<"$found")" -eq 1 ] || brand_wrong BRAND_MAC_IDENTITY "several certificates have this name, use the SHA-1 of one"
        identity="${found%% *}" signature="${found#* } (${found%% *})"
        if [[ "${found#* }" == "Developer ID Application:"* ]]; then
            sign=(--options runtime --timestamp --entitlements mac/bundle/app.entitlements)
        else
            # The certificate in the requirement: the permissions of the system go over to a new version.
            sign+=(--requirements "=designated => identifier \"$BRAND_ID\" and certificate leaf = H\"$identity\"")
        fi
        [ -z "$BRAND_MAC_KEYCHAIN" ] || sign+=(--keychain "$BRAND_MAC_KEYCHAIN")
    fi
}

brand_mac_sign() { # <application>
    codesign --force --sign "$identity" "${sign[@]}" "$1"
    codesign --verify --strict "$1"
}

brand_mac_zip() { # <folder> <archive>
    rm -f "${2:?}"
    # Without the ._ files: unpacked by another tool than Finder they would break the signature.
    ditto -c -k --norsrc --noextattr --noqtn --keepParent "$1" "$2"
}

brand_feed_file() { # macos|windows|setup|linux|linux-arm64
    local title
    title="$(LC_ALL=C tr -cd 'A-Za-z0-9._-' <<<"$(brand_title)")"
    while [[ "$title" == [._-]* ]]; do title="${title:1}"; done
    case "$1" in
        macos) echo "$title-macos-universal.zip" ;;
        windows) echo "$title-windows-x64.exe" ;;
        setup) echo "$title-windows-x64-setup.zip" ;;
        linux) echo "$title-linux-amd64.deb" ;;
        linux-arm64) echo "$title-linux-arm64.deb" ;;
    esac
}

brand_record() { # <system of brand_feed_file> <file>
    printf '%s=%s\n' name "$BRAND_NAME" id "$BRAND_ID" server "$BRAND_SERVER" folder "$BRAND_FOLDER" \
        updates "$BRAND_UPDATES" key "$BRAND_UPDATE_KEY" version "$brand_version" system "$1" \
        sha256 "$(openssl dgst -sha256 -r "$2" | cut -d' ' -f1)"
}

brand_feed() { # <system of brand_feed_file> <file> [folder]: into the folder that sign-feed.sh signs; the setup after windows
    local feed="${3:-$brand_client/target/dist/feed}" file
    [ -n "$BRAND_UPDATES" ] && [ -z "$brand_preset" ] || return 0
    file="$feed/$(brand_feed_file "$1")"
    mkdir -p "$feed"
    # An earlier version of the same; the names end alike.
    rm -f "${feed:?}"/*-"${file##*-"$brand_version"-}"{,.build} "${feed:?}/update-$1".json*
    cp "$2" "$file"
    brand_record "$1" "$file" >"$file.build"
    echo "updates    $file with its .build, to be signed: client/scripts/sign-feed.sh"
}

brand_summary() { # <signature> <file>
    printf '%-10s %s\n' name "$BRAND_NAME" version "$brand_version" server "${BRAND_SERVER:-none, asked at the first upload}${brand_preset:+, a preset}" \
        updates "${BRAND_UPDATES:-none}" \
        id "$BRAND_ID" folder "$BRAND_FOLDER" signature "$1" file "$2"
}
