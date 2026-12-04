# Supplemental upstream licence texts

Some locked packages declare a licence but omit the repository-root licence
file from their published tarball. `manifest.json` binds each such exact package
version to the verbatim text's SHA-256 and immutable upstream source commit.
The bytes are not a licence exception or an inference from another project.
The rolldown and Tailwind native packages use their own repository-root MIT
licences carried by their same-version wrappers, whose package integrity is
locked in `web/pnpm-lock.yaml`. Rolldown's bundled third-party notices are
preserved alongside its root licence.

The locked `crypto-glue` manifest declares MPL-2.0 but upstream omits a licence
file. Its mapping records that declaration and the canonical MPL-2.0 text from
a pinned SPDX licence-list revision. The KBKDF mapping uses its own repository's
licence texts and the same revision's explicit repository-wide licensing statement.

`supply.py` uses these texts only where the package has no licence file of its
own. A dependency bump requires reviewing its upstream source and updating the
mapping; no moving upstream URL is fetched by a candidate build. Unknown
licences and missing text remain findings that prevent freeze. File contents,
source relationships, frontend assets/fonts and source-location notices
still require the maintainer's redistribution review before publication.

Generated with Claude AI — please review before distribution.
