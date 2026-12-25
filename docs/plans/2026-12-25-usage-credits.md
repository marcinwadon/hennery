# Usage: a balance is not a limit

**Goal:** Settings › Usage and the rail stop showing Codex as "full" when
the account's week is at 4% and the account simply has no bought credits.

**Report (Artur, 2026-12-25 21:28, neura-dev on 0.19.0):** the ring is all
red with "—", the card says "balanc … Full", and Codex is first in the
list. The cause: codex-acp 2.18.0 reports a `credits` pool with the meter
`{meterId: "balance", unit: "credits", remaining: 0, status: "exceeded"}`
when the account has no credits; `percentOf`, `headline`, `warning`,
`meters` (web) and `fullest` (collector) count that as 100%.

**Spec:** the dispatcher's brief of 2026-12-25, rules 1–7, on top of
`docs/plans/2026-12-25-usage-on-demand.md`.

## Decisions

1. **A balance is known by its shape.** A meter with `remaining` and no
   `window`, `used_percent` or `limit` is a balance: what is left to spend,
   not a limit. The agent's name plays no part. codex-acp's `spend_cap`
   (`used`, `limit`, `window: P1M`) stays a limit; its percentage is
   `used / limit` on both sides.
2. **One rule set, two implementations, one list of cases.** The web's
   `fullest` (`web/src/lib/accountUsage.ts`, what the ring shows) and the
   collector's `fullest` (`crates/hennery-sessions/src/account_usage.rs`,
   what orders the cards) are tested against the same cases, in codex-acp
   2.18.0's shape, from `crates/hennery-sessions/tests/fixtures/quota_cases.json`.
   - a limit meter with a current reading: the highest percentage, an
     exceeded one as 100;
   - no limit meter at all and a balance that is gone (`status: exceeded`
     or `remaining: 0`): 100, red;
   - otherwise no reading.
3. **With a limit, the balance is a line.** Gone: not shown. Left:
   "Credits: 120 left" (the unit from the meter) under the meters, on the
   page and in the rail's card, with no bar and no colour. A reached plan
   limit beside credits says work goes on with them, never that it waits.
4. **Without a limit, the balance is the account's state.** Gone: the ring
   full and red, "Empty" under it, the card "No credits left", the warning
   "No credits left. New work in X waits." with no time. Left: a dashed
   ring, no warning, the balance line.
5. **Words, never a dash, for a reached limit without a reset time.** The
   ring says "Full"; the screen reader hears "limit reached, no reset time
   reported"; the warning names no time.
6. **No label is cut mid-word.** The rail card's first column takes the
   meter's whole short name and wraps when it must; the bar keeps its
   minimum width at 232 px.
7. **The frame around the rings.** Checked on the screenshots of this
   branch: see the report.

## Tasks

1. Fixture + collector: `is_balance`, `fullest` (used/limit, balance
   rules), the shared-cases test and the ordering test (Artur's case
   fails first).
2. Web model: `isBalance`, `balance`, `shownBalance`, `ring`, `fullest`,
   `meters` without balances, `tileLabel`/`warning` by rules 3–5, no
   `slice(0, 6)`; the shared-cases test and the behaviour tests.
3. Web views: the tile takes `ring()`, the rail card and the page card show
   the balance line or "No credits left", CSS for the first column and the
   line.
4. e2e: a third host whose Codex reports Artur's shape; the ring says 4%,
   the card has the week and no balance row; screenshots at 1280 px, light
   and dark, when `HENNERY_USAGE_CAPTURES` names a directory.
5. CHANGELOG under Unreleased.
