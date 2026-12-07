# Release process

The operator approved the CI/release simplification on 2026-10-17. Alpha.3 has
shipped through the previous pipeline; its genuine offline attestation fixture
is retained under `packaging/release/fixtures/alpha3`. Stable releases publish
all four channels; prereleases publish GitHub only. Merging pipeline changes
never authorizes a tag, publication, credential or settings change. The operator
separately authorizes hosted prerelease qualification before retiring the old
publisher in the final migration step.

## Delivery status and rollout evidence

Report the furthest stage with evidence and name any pending stages. Include the
local branch/commit or PR URL, the actual merge commit on `main`, and the
published release URL and tag source SHA when available. Verify the tag includes
the merge commit and check the published assets or channel readback before
reporting a release as available. An open PR, successful merge, tag and
published package each establish a different stage.

Before deploying, turn scope such as “local” into an explicit target list.
Name the collector and the URL serving its web UI, each intended agent host,
and any separately installed operator CLI in scope. Keep a status for each
target so a partial rollout stays visible. After activation, verify:

- **Collector** — check health and read `collector_version` and
  `source_commit` from `GET /api/capabilities` on the intended origin using
  an authorized client. Compare with the expected release and source.
- **Web UI** — load the intended public entry point afresh and compare the
  loaded page version with the collector version in the footer. If the change
  is in the frontend or its data, verify the expected behavior or data from that
  served page. The footer's commit identifies the collector process.
- **Agent hosts** — check each intended host reconnected and reports the
  expected version in Hosts. For same-version builds, resolve the executable
  behind the running service's PID and check its `hennery --version` source
  against the expected SHA. Check the operator CLI independently when in scope.

Record the observed version/source, check time and result per target. Mark
any unreachable or unchecked target as unverified. A new package, changed
configuration, successful restart, or a healthy endpoint alone leaves the
corresponding identity check pending.

## Trust and maintainer setup

The maintainer reviews the source and `.github/workflows/release.yml`, then
creates a signed annotated `v<version>` tag. Two signing keys are pinned, and
a tag must carry exactly one valid signature from one of them:

- `F26C7F594DFE84D131703AFC23E5A318AE8D2861`, the YubiKey signing subkey. A
  physical touch is not a release requirement;
- `AF4FB6FF51F0D0352890862760368CA460C6C8B8`, a standalone ed25519 software
  signing key held on the personal development host, so a release can be signed
  without the YubiKey. It has no expiry and is not a subkey of the YubiKey's
  primary key, so no certification by that key was needed.

`tag_signature.py` verifies a freshly fetched annotated object, its direct
commit target and the signer, which must be one of `FINGERPRINTS`, in an
isolated public-only keyring holding `packaging/release/maintainer.asc`. The
generated installer, the README bootstrap and the `hennery-release` crate
metadata accept the same two fingerprints. The signing keys' custody remains
the maintainer's responsibility.

The Personal key's public part was published to the account's GitHub GPG keys
and keys.openpgp.org before [its trust change](https://github.com/marcinwadon/hennery/pull/407)
landed. The [v0.10.0 release](https://github.com/marcinwadon/hennery/releases/tag/v0.10.0)
uses that signer. The README bootstrap requires corroboration from all three
locations. For a future key addition or revocation, the maintainer coordinates
the public key records on both services with the pins in reviewed source.

The source signature authorizes source. GitHub/Sigstore provenance binds payload
digests to the exact tag/workflow and source SHA, without binding a unique run or
attempt. Another valid attestation of identical bytes from that signed source is
accepted. Runners, compiler/dependencies, GitHub/OIDC/Sigstore and installed
verifier tools remain trusted. This does not claim reproducible builds or a
later hardware signature over bytes.

The `release` environment, tag rulesets and immutable-release setting are
already configured, according to the parent. The maintainer verifies their
actual settings before enabling publication:

- `release` requires exactly the maintainer's User review, permits only `v*` tag
  deployments and explicitly disables administrator bypass. Self-review is
  permitted for the sole maintainer. No publishing credentials are repository
  secrets. The examples in `.github/release-environment.example.json` and
  `.github/release-branch-policy.json` describe this boundary.
- The creation ruleset permits only the owner's User ID to create `v*`; the
  separate update/deletion ruleset has no bypass actors. Replace placeholder
  owner ID 0 in the checked-in examples. Never move/delete tags or reuse versions.
- Immutable releases are enabled. The approved publisher creates a draft,
  uploads and reads back the complete asset set, publishes and requires GitHub's
  immutable state. An incomplete frozen release requires a new signed version.
- The built-in job `GITHUB_TOKEN` supplies `contents: write` only in the one
  environment-protected `publish` job. There is no stored upload credential,
  upload App, staging environment, held storage or settings-audit approval tuple.

**Accepted limitation:** one approval is guaranteed in the authorized workflow,
not for every possible repository publication. A repository writer, including
someone using the maintainer's SSH push key, can run a branch workflow requesting
`contents: write`. It can publish genuine already-attested bytes early for an
existing tag, or freeze an incomplete immutable release and block that version.
Consumers reject bytes without the signed source/tag and exact tagged-workflow
provenance. This is accepted early-publication/denial-of-service exposure, not an
artifact-tampering guarantee failure. No additional service or App is authorized.
Document the affected release, withhold moving aliases and roll forward with a
new signed version.

## Switches, credentials and acceptance

Switches default off; only the operator changes their platform values:
`RELEASE_PUBLICATION_ENABLED`, `RELEASE_GITHUB_ENABLED`,
`RELEASE_HOMEBREW_ENABLED`, `RELEASE_CRATES_ENABLED`, `RELEASE_GHCR_ENABLED`
and the temporary `RELEASE_CRATES_BOOTSTRAP_ENABLED`.
Channel selection is fixed by tag: prereleases use GitHub only; stable uses
GitHub, Homebrew, crates.io and GHCR. The corresponding switches must also permit
publication. Additional channels require complete immutable GitHub publication.

Long-lived channel credentials exist only as `release` environment secrets and
are passed only to their final channel step, after verification. Homebrew uses
`RELEASE_HOMEBREW_TOKEN`, limited to contents write in the public
`marcinwadon/homebrew-tap` repository's `main` branch, with no workflows/admin
permission or main-repository write authority. The maintainer confirms the scope
of a fine-grained PAT or already supplied tap-only App installation token; this
pipeline never mints/refreshes an App token. `GHCR_PUBLISH_TOKEN` is a dedicated
GHCR credential, with `GHCR_PUBLISH_USER` as a non-secret environment variable.
Confirm the registry-supported credential kind and least required package scope.
The ordinary `GITHUB_TOKEN` must have package Actions access READ, without
inherited write/admin access.

After setup, the maintainer separately authorizes GHCR's disposable branch-job
negative acceptance, using only its ordinary `GITHUB_TOKEN` with requested
`packages: write`. `post_setup.py` first requires an authenticated 200 read of a
known digest, then an authoritative 403 from the attempted canary write.
Authentication/network errors or a failed read do not prove denial. If this
creates a canary, stop and repair access before enabling GHCR. The test itself
can write if setup is wrong; it was not run during implementation.

`settings_audit.py` is a maintainer-local inspection helper, never called by a
publisher. It checks the signed tag before using the maintainer's own settings
access and records API settings plus explicitly confirmed registry
observations. Its `--payload`, `--observations` and create-only `--output` inputs
produce a local acceptance record. This report is neither publication authority
nor an approval digest. Start from
`packaging/release/example-observations.json`; replace observations with verified
facts, never merely copy them. No CI administration credential is needed.

The offline verifier test runs the pinned CLI against genuine alpha.3 checksums,
metadata and provenance, with network access disabled by proxy. Altered bytes,
wrong source, repository, workflow, tag, issuer or predicate must fail. It creates
no signatures or transparency-log entries. The fixture does not prove the new
workflow's hosted OIDC issuance, approval handling or remote publication.

GitHub's protected environment supplies one approval per publishing attempt,
including publish-only retries. Self-approval is permitted for the sole
maintainer. No API review-history interpretation, special comment, age limit or
rerun count grants authority. Confirm actual first-run and retry behavior during
the separately authorized hosted qualification.

## crates.io bootstrap, then trusted publishing

Normal operation exchanges OIDC only after verification. Every one of the seven
production crates must trust repository `marcinwadon/hennery`, workflow filename
`release.yml` and environment `release`; repository/workflow alone is insufficient.
A failed exchange never falls back to a stored token.

For the first claim of unregistered crate names, the maintainer:

1. Confirms ownership/availability of all seven names and corresponding source,
   reviews the frozen packages and authorizes this channel explicitly. Creates
   one short-lived crates.io API token scoped to publishing new crates/versions
   for this exact seven-crate closure, without owner/admin/yank privileges.
   Stores it only as `RELEASE_CRATES_BOOTSTRAP_TOKEN` in `release` and records
   the expiry/revocation owner locally. No token is committed or printed.
2. Reviews the stable all-channel release and separately enables the
   global/GitHub/crates switches and temporary bootstrap switch only after the
   relevant acceptance above. Approves the same protected `publish` job. The
   explicit bootstrap mode uses the existing frozen-byte API uploader; it never
   invokes `cargo publish` or rebuilds packages.
3. The publish job verifies the complete release once before credentials. The
   uploader checks frozen crate digests at each write, in dependency order:
   `hennery-proto`, `hennery-kernel`, `hennery-view`, `hennery-host`,
   `hennery-gateway`, `hennery-sessions`, `hennery`.
   Existing identical crate versions are idempotent; mismatching bytes,
   ambiguous state or missing source refuse. Registry visibility is checked
   before dependent crates proceed.
4. Once names exist, configures trusted publishing for **each** crate with that
   exact repository, `release.yml` and `release` environment. Confirms all seven
   settings and the ordinary branch/environment-less OIDC refusal. A partial
   configuration cannot qualify normal publication.
5. Revokes the bootstrap token at crates.io, confirms revocation, removes the
   environment secret and disables `RELEASE_CRATES_BOOTSTRAP_ENABLED` on both
   success **and abandonment**, including partial or cancelled bootstrap. This
   is maintainer cleanup, not a claim that the workflow can revoke a long-lived
   token. Then qualifies normal OIDC publication; no stale secret fallback.

If bootstrap stops after some crates, keep the dependency order and reconcile
already-existing identical versions under renewed approval while the original artifacts remain available. If abandoning, revoke immediately. Restart later with a new explicitly
scoped bootstrap token and, when required, a new signed version. Never replace a
published crate or treat a registry error as absence.

## Waiting for required CI

Use `packaging/ci_watch.py` with the full source SHA and explicit run IDs to
monitor core CI and packaging together. See [the watcher guide](ci-watcher.md).
Its process polls internally and persists changes; the agent should inspect the
actionable result instead of repeatedly interpreting unchanged logs. A failed
job can be investigated while other jobs finish. An unchanged status does not
justify another build or a broader test run.

When the agent can park, start the watch under an independent supervisor with
`--resume` and the owning session as the wake-up target. Record the wait on
the work item while CI is pending. After the wake-up, check the exact-source
result on GitHub and follow the existing publication approvals.

## One tagged run, one protected publisher

Before tagging, synchronize the workspace and web package versions, exact
internal dependency pins, lockfile, README install examples and the CLI's
cargo-binstall `signer-identity` tag URL. Check them with
`nix develop -c node --test packaging/binstall-policy.test.mjs`
and `nix develop -c pnpm --dir web test src/lib/releaseVersions.test.ts`.

The tag-only `release.yml` calls read-only reusable `packaging.yml`. Main builds
the UI, audits dependencies and qualifies all three native archives, their OCI
images, installers and Homebrew operations. Stable main candidates also qualify
all seven crate tarballs and retain every selected channel's complete payload.
PRs run Linux packaging only, with crate acceptance selected by package metadata,
dist configuration and crate packaging changes. Core macOS smoke runs on main,
with full macOS/ARM suites weekly.

Record the agreed PR numbers before preparing a release. Fetch `origin main`,
pin the full candidate SHA, and check the whole agreed set before signing or
pushing the tag. A PR can be merged on GitHub and still be missing from an older
candidate. An open, closed unmerged, or excluded required PR keeps the release
pending until it is included or the operator explicitly changes the scope.

For an authorized release from Personal, run this on the host holding the
software signing key in a full checkout with `GH_TOKEN` set to a GitHub token
with read access to PRs and Actions. Set `personal_gnupghome` to the configured
signing GnuPG home, `source_sha` to the chosen full SHA and `release_tag` to
the authorized version. Replace the example PR numbers with the agreed set:

```sh
GNUPGHOME="$personal_gnupghome" nix develop .#release -c python3 packaging/release/pre_tag.py \
  --source "$source_sha" --require-pr 123 --require-pr 124 \
  --sign-personal-tag "$release_tag"
```

Use `--no-required-prs` only when the agreed set is empty. Without the signing
option the preflight is read-only. It returns the candidate SHA, included PR
merge commits and exact main CI and packaging run IDs. With the signing option
it also creates a local annotated tag and records the signing host and software
fingerprint. Save the receipt with the release record. Push only the checked
tag. If the SHA or scope changes, rerun the preflight. The tagged workflow
independently verifies the signature and the exact-source qualification.

The Personal command selects the pinned software fingerprint explicitly and
disables PIN/passphrase prompts. If it reports an unavailable key, use the
configured GnuPG home on Personal. If the software key is locked, its custodian
unlocks it on Personal and retries. The GitHub `release` environment still
requires the maintainer's approval before publication.

For intentional YubiKey signing, run the read-only preflight first and select
the pinned YubiKey subkey explicitly. The maintainer performs this step on the
Mac with working graphical `pinentry-mac`. If its window fails to appear or
GnuPG reports a bad PIN, stop the signing attempt and report the host, step and
error. The maintainer checks graphical pinentry before a retry. Enter the PIN
only in that graphical window.

Tags run fresh dependency audits, then reuse that successful main run's immutable
payload and all three Homebrew proof artifacts. The selector refuses another
source, workflow, event or branch, expired/ambiguous artifacts, changed ZIP
digests, incomplete channels/targets or native proofs for different checksums.
Archive, crate, installer and image bytes remain unchanged. Only the unsigned
candidate's metadata and private checksum list are replaced to bind the verified
signed tag object; a receipt records the original main artifact IDs/digests and
fresh tag audit reports are included in the attested closure. No macOS runner or
second native build is needed after tagging. Missing qualification requires a
new main preparation commit, rather than a fallback build under the tag.

The development shell skips repeated OpenSSL upstream tests at shell startup;
the production Nix package still runs the complete upstream suite on each
qualified platform. This does not change native archive acceptance.
Actions remain commit-pinned. Native YAML dependencies and actionlint replace
custom job-name, DAG and command-order policing.

Build/acceptance jobs have read-only contents and no publishing secrets. The
separate `attest` job alone adds OIDC/attestation write. It attests the private
checksum list, public checksum list and every payload, then writes a run summary showing every asset/hash, bundle
hash, tag/source, channels/targets and immutable artifact IDs.
The maintainer approves that summary. There is no draft before approval; this
is the deliberate trade-off for keeping all authorized draft mutation protected.

The single `publish` job enters `release`, downloads the immutable artifact ID
from the original producing attempt, verifies the checksum closure, tag and
attestations once, saves a job-local manifest of verified digests, creates/uploads
the draft, reads back uploaded bytes,
publishes and requires immutable state. It then serially runs selected/enabled
Homebrew, crates and GHCR steps. Each checks only its frozen files against the
verified manifest before sending them. Final live remote readbacks remain for
every channel; local qualification and cryptographic checks are not repeated.
The job has contents write, Actions/attestations read and OIDC write; other
permissions are absent. Job permissions exist at job start; scripts do not mint
the built-in token only after verification.

The active GitHub host is the pinned standard `gh release` client. The wrapper
uses `create --draft --verify-tag --latest=false`, `upload` without `--clobber`,
`download` into a fresh directory for byte-hash comparison, and
`edit --draft=false --verify-tag --latest=false`. It checks the CLI's
`isImmutable` field after publication; `create` alone does not enable repository
immutability. It refuses unapproved/duplicate assets, mismatching bytes, wrong
tag/prerelease state and any ambiguous command failure. The standard client owns
HTTP authentication, redirects and pagination. Uploads form one CLI batch after
local digest checks; a partial upload is reconciled on the next approved attempt.

Authenticated GitHub transport stays in the publisher parent. Verifier children
receive only an explicit credential-free allow-list and fresh private Git/GPG,
GitHub CLI and Docker/ORAS configuration, including no GitHub or Actions/OIDC
tokens. The crates writer asks the parent to revalidate over private pipes; it
does not spawn a verifier with its upload token.

GitHub receives exactly six uploaded assets: three native archives, installer,
`SHA256SUMS` and `hennery.spdx.json`. No custom hennery or dependency source
archives are uploaded. Under the operator's correction of 2026-10-18, hennery's
AGPL source is available at the signed tag/source commit and in GitHub's automatic
**Source code** downloads. Those automatic downloads are outside the uploaded
asset set and checksum list. Embedded `THIRD-PARTY-NOTICES.txt` identifies each
MPL crate's name, exact version, crates.io source download URL and upstream
repository, and links hennery's signed tag and automatic source archives.
See the [source-location policy](../packaging/release/README.md#assets-and-verification).

Formula, per-file sums, per-target SBOM/advisory/builder records, runtime/licence
findings, metadata, identity, dist manifests and Sigstore bundles remain Actions
artifacts or attestation inputs. Crate source notices point to the immutable
public source commit. Their local preparation snapshot is not staged or uploaded;
the publisher no longer requires a custom source asset. Release notes go in the
body and the formula goes to the tap.

Public `SHA256SUMS` covers the other five downloads. Its internal frozen name is
`public-SHA256SUMS`; upload copies those attested bytes under `SHA256SUMS`.
The private full-payload checksum closure is retained for publisher/channel
verification and recovery. Consumers fetch bundles anonymously by digest from
GitHub, then use official `gh attestation verify --bundle`; they require neither
an account/token nor public metadata/bundle assets. The exact README block
checks alpha.3 as well as the lean asset set. A cached offline bundle can be
provided separately.

Consumers independently verify the signed tag, the attested canonical
`SHA256SUMS` and each consumed payload. The exact certificate identity is
`https://github.com/marcinwadon/hennery/.github/workflows/release.yml@refs/tags/<exact-tag>`.
Use exact `--cert-identity`, source ref and source/signer digest constraints,
GitHub's OIDC issuer and hosted-runner requirement. Do not combine the mutually
exclusive `--cert-identity` and `--signer-workflow` options. No certificate JSON field parsing or invocation-URI matching is
required. The
supported CLI enforces these identity and digest constraints. New schema-3
metadata omits producing-run identity; legacy schema-2 alpha.3 metadata remains
readable, with its historical `attesting` field ignored as authority.

Use independently trusted installed verification tools/key and reviewed source;
never execute a downloaded installer/verifier to authenticate itself. Native
cargo-binstall remains disabled without a reviewed bridge enforcing this policy.
Authenticate source before evaluating a release flake, and use its verified full
commit SHA. Preserve public source availability, licence notices and rollback backups.

## Failure and recovery

Retry **only `publish`**, with renewed environment approval and the original
immutable artifact IDs, accepted payloads, checksum list and bundles. No special
approval comment, recovery-age limit or retry-count budget applies. Never rerun
all or rebuild under an old version. Producers/attesters refuse attempts beyond
the initial build; a later publisher is not a new producer. Missing, deleted or
expired originals, conflicting remote bytes or an incomplete immutable release
require a new signed version. Withhold aliases and document the incomplete
release until recovery is verified.

In the original tag run, use GitHub's failed-job rerun only when `publish` was
the failed job and `attest` completed successfully. Confirm the original attested
artifact ID against the attester's summary before approving again. Never choose
the all-jobs rerun. If a producer/attester failed, or an original artifact is
unavailable, repair the cause and use a new signed version. The final publishing
summary records each channel step's outcome and original artifact ID even after
failure. A failed/cancelled channel may already have written remotely; its step
outcome is diagnostic, not proof of absence. Verify its remote state before
retrying. The workflow writes no moving GitHub aliases. From 0.1.4 onward,
GHCR receives its version tag and, for stable releases, `latest` after successful
image upload and remote attestation readback. The 0.1.3 image has no tags; use
`ghcr.io/marcinwadon/hennery@sha256:48de562c392a47c0273b901330601c67d89766af6bf0f637d0fec0df441f9aad`.

- Before immutable GitHub publication, reconcile the draft's exact asset set.
  Upload only verified missing assets; extra/different bytes refuse. If the
  publish response is lost or ambiguous, first inspect/re-verify the public
  immutable release. A matching complete immutable release is an idempotent
  success on retry; an incomplete/conflicting frozen release needs a new version.
- After Homebrew, read back the exact frozen formula and confirm its atomic CAS
  update. Identical content is a no-op. Same-version differences, downgrade,
  parse failure, concurrent update or ambiguity stop; reconcile before retry.
- After each crate, reconcile registry/index/download digests before continuing.
  A partial graph resumes only with identical bytes; wrong digests/ambiguous
  authentication stop. Apply bootstrap revocation on abandonment even if some
  names/versions already exist. Published crates cannot be replaced.
- After GHCR, preserve and reconcile the accepted index/platform digests. Attach
  preverified provenance and SBOM bundles with standard ORAS transport, then use
  `gh attestation verify --bundle-from-oci` on fetched immutable subjects with the
  same tag/source/workflow policy. Use `--predicate-type https://slsa.dev/provenance/v1`
  for provenance and `--predicate-type https://spdx.dev/Document/v2.3` for official
  `actions/attest-sbom` output (image and binary SBOMs). No canonical seven-referrer
  manifest set or fixed creation timestamp is required. Duplicate valid attachments on retry are
  acceptable; different image digests, invalid provenance and ambiguous writes
  stop publication. Only the remote readback verifier receives the job's
  `GH_TOKEN`; registry credentials and `GHCR_PUBLISH_TOKEN` remain excluded.
  After readback succeeds, reconcile the version tag again: matching bytes are
  reusable and differing bytes refuse. Copy the verified index digest to an
  absent version tag, then update `latest` for a stable release. Read each
  written tag back against that exact index digest. A prerelease receives only
  its version tag if GHCR is enabled for it; current channel selection is stable-only.

Public install, Homebrew service/PATH, crate UI/source and image runtime
acceptance remain maintainer-owned after authorized publication. Stop services,
back up complete data/config/keys and check schema compatibility before rollback.
Restore a compatible backup or ship a forward fix rather than overwriting
immutable versions. Retain source availability at the signed tag and document remediation.

## Qualification before legacy cleanup

The operator separately authorizes a new prerelease through this simplified
workflow. Confirm genuine official-action OIDC attestations, the protected
environment's approval and renewed publish-only approval, unchanged original
artifact IDs on retry, exact downloaded public hashes and GitHub's immutable
state. Confirm a publish-only retry of already published matching bytes performs
no uploads. Preserve the run URL, artifact IDs, hashes and acceptance observations.
Local TLS/CLI and genuine alpha.3 fixture tests cannot certify these hosted
services. Alpha success covers GitHub only; stable four-channel acceptance and
crates trusted-publishing/GHCR access checks still require their own authorization.

Until that evidence exists, `publication.py` and `publish.py` remain as inactive
legacy source. They are not imported by the active runtime, selected by any
workflow or available as an automatic fallback. After successful hosted proof,
delete those two modules in a small cleanup PR. Implementation and merge do not
authorize this qualification, new tags, credentials, settings or publication.

Generated with Claude AI — please review before distribution.
