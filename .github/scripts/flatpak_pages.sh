#!/bin/bash
# flatpak.yml's "Assemble the Pages tree": puts `merged` (the OSTree repository),
# the site and the package repositories into pages/.
#
# Environment: APP_ID, SIGNING ("true" or not), GPG_HOME, GPG_KEY_ID.
set -euo pipefail

has_files() { [ -d "$1" ] && [ -n "$(ls -A "$1")" ]; }

mkdir -p pages
# Optional, so this workflow and the site can land in either order.
if has_files site; then
  cp -R site/. pages/
else
  echo "site/ is absent or empty; publishing the remote without a landing page"
fi
# Copied rather than kept twice under site/, and named there by role so that a
# rename here never reaches the HTML. The banner is packaging/banner.svg, not
# under icons/: only the README also uses it, so nothing else catches a wrong path.
cp "packaging/icons/hicolor/scalable/apps/$APP_ID.svg" pages/favicon.svg
cp packaging/banner.svg pages/cordial.svg
mv merged pages/repo

# Each is absent until its workflow has a signing key, or if the download failed.
add_repo() { # downloaded folder, name on the site, name in the log
  if has_files "$1"; then
    mv "$1" "pages/$2"
  else
    echo "no $3 repository artifact available; publishing without /$2/"
  fi
}
add_repo apt-repo apt apt
add_repo rpm-repo rpm dnf
# Complete as it stands: its gpgkey= is a URL, which 404s until yum.yml has
# signed something.
cp packaging/cordial.repo pages/cordial.repo

# A pacman repository with a file over Pages' 100 MB limit is left out: failing
# the job would stop every Flatpak update over a package no Flatpak user installs.
if [ -d pacman-repo ] && [ -n "$(find pacman-repo -type f -size +99M)" ]; then
  echo "::warning::pacman repository has files over 100 MB; publishing without /arch/"
  find pacman-repo -type f -size +99M
  rm -rf pacman-repo
fi
add_repo pacman-repo arch pacman

# deploy-pages does not run Jekyll, which would skip names beginning with _ or .,
# but an OSTree repository is not worth betting on that.
touch pages/.nojekyll

cp packaging/cordial.flatpakrepo packaging/cordial.flatpakref pages/
if [ "$SIGNING" = true ]; then
  gpg --homedir "$GPG_HOME" --export "$GPG_KEY_ID" > pages/cordial.gpg
  printf 'GPGKey=%s\n' "$(base64 -w0 < pages/cordial.gpg)" |
    tee -a pages/cordial.flatpakrepo >> pages/cordial.flatpakref
else
  # An unsigned remote is the absence of the line. Never write an empty GPGKey=:
  # flatpak refuses the file with "Invalid gpg key" (ADR-104).
  echo "no signing key; the .flatpakrepo and .flatpakref are published without a GPGKey line"
fi
