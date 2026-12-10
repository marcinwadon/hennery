# Existing conversation: ACP v1 to v2

An operator explicitly requested a live provider check of the resume override.
The opt-in test `pinned_claude_v1_to_v2_resume_preserves_conversation` uses the
real collector REST API, real host and installed pinned Claude adapter. It
copies the explicitly supplied credential file into a disposable home. It
does not touch existing operator sessions or restart a service.

The test starts in v1, asks Claude to retain a random marker, parks, resumes
with required v2, checks negotiated protocol and native identity, then asks for
the marker without including it in the second prompt. It also checks immutable
history and a subsequent ordinary resume retaining v2. Two provider turns are
intended. Routine CI ignores this test.

## Attempt on 2026-12-08

- Candidate implementation: `82c50ecc` plus the opt-in test.
- Claude adapter: `0.115.0`; TypeScript ACP SDK: `2.12.0`;
  Claude agent SDK: `0.3.336`.
- Isolated host connected; catalog discovery and v1 session creation succeeded.
- The first provider turn failed: OAuth session expired and could not refresh.
- The supplied source credentials were expired. No v2 resume was attempted.
- Result: **blocked by provider authentication; no live cross-version pass**.

## Retry on 2026-12-08 after renewed authentication

- Tested commit: `4c758671f8b7142d4fb83f267510b2dd9bdf5196`.
- Same pinned adapters, isolated harness and exact test invocation.
- Result: **1 passed, 0 failed**, two genuine provider turns, 5.80 seconds.
- Required v2 negotiated successfully after parking the v1 conversation.
- Native agent session ID and cwd remained unchanged.
- Stored history retained its original entries unchanged.
- Claude recalled the random marker from the v1 turn without the v2 prompt
  supplying its value.
- A subsequent ordinary Resume retained v2 and the same native identity.
- The scratch session was closed and the isolated host shut down normally.

This verifies the Linux Claude cross-version path for these pinned inputs;
it is not a three-platform release qualification or a deployment result.

After the operator refreshes the source login, repeat the exact test using an
explicit credential file and the matching installed pinned adapter set:

```sh
HENNERY_D4_PINNED_ADAPTER_ROOT=/absolute/path/to/adapter-set \
HENNERY_D4_CLAUDE_AUTH=/private/path/to/credentials.json \
nix develop -c cargo test -p hennery-testkit --test delegation_live --locked -j 2 \
  pinned_claude_v1_to_v2_resume_preserves_conversation -- \
  --ignored --exact --nocapture --test-threads=1
```

Retain raw output privately with mode 0600. A passing attachment or catalog
probe alone does not establish authentication or preserved model context.
