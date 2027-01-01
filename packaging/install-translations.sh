#!/usr/bin/env bash
# Compile po/*.po into <prefix>/share/locale, where the launcher looks: beside its own
# bin/. Every package runs this. To try a translation from a checkout, give it `target`.
#
#     packaging/install-translations.sh PREFIX
set -euo pipefail
prefix=$(realpath -m -- "${1:?usage: install-translations.sh PREFIX}")
cd "$(dirname -- "${BASH_SOURCE[0]}")/../po"
for po in *.po; do
    dir="$prefix/share/locale/${po%.po}/LC_MESSAGES"
    install -d "$dir"
    msgfmt -o "$dir/cordial.mo" "$po"
    chmod 644 "$dir/cordial.mo"
done
