#!/bin/bash
# flatpak.yml's "Assemble the Pages tree": puts `merged`, the site and the
# package repositories into pages/.
set -euo pipefail
mkdir -p pages
# The website, which lives in site/ and belongs to whoever writes it.
# Copied if it is there and skipped without complaint if it is not, so
# that this workflow and the site can land in either order.
if [ -d site ] && [ -n "$(ls -A site 2>/dev/null)" ]; then
  cp -r site/. pages/
else
  echo "site/ is absent or empty; publishing the remote without a landing page"
fi
# The page's icons, copied from the ones the package and the README
# already use rather than duplicated into site/. There is one drawing
# of each and this is what keeps it that way: a second copy under
# site/ would be the one that goes stale, and nobody diffs an SVG.
#
# Two files because they are two different pictures. The square one
# is the application icon, which is what a browser tab wants; the
# 680x480 one is the banner at the top of the README, which is what
# the page shows at size. Naming them by role here rather than by
# app-id means the rename that happened today does not reach into the
# HTML as well.
cp "packaging/icons/hicolor/scalable/apps/$APP_ID.svg" pages/favicon.svg
#
# **The source path is the banner's real name, and getting that wrong
# broke every Flatpak run for a day.** The commit that renamed these
# renamed the *destinations* here by role, exactly so a future rename
# would not reach the HTML -- and then left the source pointing at
# `packaging/icons/$APP_ID.svg`, which is the file it had just moved to
# `packaging/banner.svg`. The step failed with `cp: cannot stat` and
# took the whole Pages deploy with it. Nothing else references the
# banner but the README, so nothing else caught it.
cp packaging/banner.svg pages/cordial.svg
mv merged pages/repo

# The apt repository, downloaded above from apt.yml's latest green
# run. Absent until a maintainer adds APT_GPG_PRIVATE_KEY /
# APT_GPG_KEY_ID -- see docs/design/apt-repository.md -- at which
# point apt.yml starts producing one and this step starts finding
# it, with no change needed here.
if [ -d apt-repo ] && [ -n "$(ls -A apt-repo 2>/dev/null)" ]; then
  mv apt-repo pages/apt
else
  echo "no apt repository artifact available; publishing without /apt/"
fi

# The dnf repository, downloaded above from yum.yml's latest green
# run. Absent until a maintainer adds RPM_GPG_PRIVATE_KEY /
# RPM_GPG_KEY_ID -- see docs/design/rpm-repository.md -- at which
# point yum.yml starts producing one and this step starts finding
# it, with no change needed here. packaging/cordial.repo is a
# complete, static file rather than one this step appends a key
# line to the way it does for cordial.flatpakrepo below: its
# gpgkey= is a URL, not an embedded key blob, so the file is
# correct whether or not anything is at that URL yet -- it just
# 404s honestly until yum.yml has actually signed something.
if [ -d rpm-repo ] && [ -n "$(ls -A rpm-repo 2>/dev/null)" ]; then
  mv rpm-repo pages/rpm
else
  echo "no dnf repository artifact available; publishing without /rpm/"
fi
cp packaging/cordial.repo pages/cordial.repo

# The pacman repository, downloaded above from pacman.yml's latest
# green run. Same absent-until-secret shape as /rpm/ above -- see
# docs/design/pacman-repository.md.
#
# A pacman repository with a file over Pages' 100 MB limit is left
# out rather than allowed to fail this job: that is what stopped
# every Flatpak update from 2026-09-28, over a package nobody
# installing the Flatpak needs.
if [ -d pacman-repo ] && [ -n "$(find pacman-repo -type f -size +99M)" ]; then
  echo "::warning::pacman repository has files over 100 MB; publishing without /arch/"
  find pacman-repo -type f -size +99M
  rm -rf pacman-repo
fi
if [ -d pacman-repo ] && [ -n "$(ls -A pacman-repo 2>/dev/null)" ]; then
  mv pacman-repo pages/arch
else
  echo "no pacman repository artifact available; publishing without /arch/"
fi

# Belt and braces. deploy-pages serves the artifact verbatim and does
# not run Jekyll, but Jekyll skips paths beginning with _ or . and an
# OSTree repository is not worth betting on that staying true.
touch pages/.nojekyll

cp packaging/cordial.flatpakrepo pages/cordial.flatpakrepo
if [ "${SIGNING}" = "true" ]; then
  gpg --homedir "${GPG_HOME}" \
      --export "${GPG_KEY_ID}" > pages/cordial.gpg
  printf 'GPGKey=%s\n' "$(base64 -w0 < pages/cordial.gpg)" \
      >> pages/cordial.flatpakrepo
else
  # Nothing is appended, and that is not an oversight.
  #
  # This used to write `GPGKey=` with an empty value, on the recorded
  # belief that an empty key is how a .flatpakrepo states "unsigned"
  # in a form flatpak parses, where omitting it says the same thing by
  # accident. That belief was wrong, and it was wrong in the way that
  # costs most: the file looked more careful and did not work.
  #
  # Measured against the deployed remote with flatpak 1.18.0:
  #
  #   GPGKey=      -> error: Invalid gpg key      (remote-add fails)
  #   omitted      -> accepted; gpg-verify=false,
  #                   gpg-verify-summary=false, and
  #                   app/io.github.luohoa97.Cordial/x86_64/master lists
  #
  # So an unsigned remote is expressed by the absence of the line, and
  # the README is where "this remote is unsigned" gets said to a human
  # in a form a human reads.
  echo "no signing key; the .flatpakrepo is published without a GPGKey line"
fi
