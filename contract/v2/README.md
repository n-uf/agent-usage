# Usage exchange contract, version 2

How programs that read AI usage limits share what they measured, without a daemon, a common
folder or a token. Each program writes files in a folder of its own and may read its peers'. All
of them pick a value with the same rules, so they show the same one.

This is this repository's own contract. The files one level up are a verbatim copy of another
one, and nothing here changes them.

| File | What it defines |
|---|---|
| [`record.schema.json`](record.schema.json) | `schemaVersion: 2`. What one writer publishes about one seat and product: meters, balances, and the latest check per source. |
| [`result.schema.json`](result.schema.json) | `resultVersion: 1`. The selection from every record at one time. |
| [`subscription.schema.json`](subscription.schema.json) | `registerVersion: 1`. What was purchased and until when. Private to its owner and apart from any measurement. |
| [`fixtures/`](fixtures) | Input and expected output for an implementation in any language. |

The three versions move independently of each other and of the library's. A change of meaning
needs a new version and, for a record, a new folder beside `v2`. A new member does not: a reader
ignores one it does not know, and takes one that is absent as not said. (`level`, `pace` and
`blocker` came to `resultVersion: 1` that way, and `verifiedIdentity` to both it and
`schemaVersion: 2`.)

## Whose limits: the seat key

```text
<vendor>/s-<hex>       hex = first 8 bytes of SHA-256("seat:v1" NUL vendor NUL account NUL organization)
<vendor>/local-<hex>   hex = first 8 bytes of SHA-256("local:v1" NUL machine NUL vendor NUL product NUL profile)
<vendor>/named-<slug>  a name the operator gave
```

- Vendors, products, profiles and names are `^[a-z0-9][a-z0-9-]{0,31}$`.
- An id loses the ASCII white space round it (space, tab, LF, VT, FF, CR). It is lower-cased only
  if all of it is a UUID in the 8-4-4-4-12 form. Any other id keeps its case.
- An id with a NUL or another control character (Unicode category Cc), or longer than 512 bytes,
  is refused.
- An absent organization is the empty string. A vendor whose limits always belong to an
  organization (`anthropic`) needs one before anything is published.
- An address, a display name, a profile's name or a folder is never an input.
- A `local-` key takes no evidence from other programs and is never exported or acted on.
- A key correlates readings. It does not prove who sent one.

**Attributing a tokenless Claude reading.** Read the folder's `oauthAccount` before the process
starts and again after it answers, and take the process's own word (address and organization
name) from its `initialize` answer. Publish only when both ids are there and equal in both reads,
the process's word agrees with the record, and no other known folder has the same words under
other ids. Anything else is `fixtures/identity.json`'s `bracket` errors, and publishes nothing, a
failed check included. When the account changed or the process runs on another one
(`switched_during_read`, `process_mismatch`, or the folder names another seat right before the
write), drop the numbers and answer `degraded: "identity_changed"`. Otherwise show them locally,
with `seatKey: null`.

**`verifiedIdentity`** is optional and says how the writer knew whose its measurements are:
`bracketed` when the account's stable ids were read before and after the measurement and were the
same, as above; `claimed` when it was told, or read them once. It is the writer's own word, which a
reader cannot check, and no value is selected by it. One word stands for every window and credit in
the record: a writer that keeps older ones beside new ones writes the weakest they came with, where
not said is weaker than `claimed`. A result says it the same way, of the records its selected windows
and credits came from.

## Files

`<root>/readings/v2/<product>/<vendor>/<rest of the seat key>.json`, one record each, at most
256 KiB. Only the owner of `<root>` writes there. Folders are `0700` and files `0600`. A writer
flushes a temporary file in the same folder and renames it over the target. It never replaces a
record with a newer `schemaVersion`. A reader follows no link below the root, checks that the
record's own `vendor`, `product` and `seatKey` match the path, and never creates a peer's folder.

A record holds no address, name, path, prompt or credential. The outcomes `no_sign_in` and
`access_denied` are about one user's machine, not about the seat: a writer files them as
`unavailable`, so that others know the source was just tried and not why it gave nothing.

**The refresh lock.** Whoever asks a provider about a seat holds an exclusive `flock` on
`<temporary folder>/n-uf-au/v2/locks/<vendor>.<rest of the seat key>.<quota domain, else product>.lock`
meanwhile. The temporary folder is the system's word for this user, never `$TMPDIR` or `$HOME`:
`confstr(_CS_DARWIN_USER_TEMP_DIR)` on macOS; `$XDG_RUNTIME_DIR` on Linux when it is the user's own
and `0700`, else `/tmp/n-uf-au-<uid>`. The three folders are `0700`, the file is `0600`, opened
without following a link and never deleted. A program that uses the library asks it for the path
(`au_v2_lock_path`) and does not build its own.

## Words on the wire

| Member | Values |
|---|---|
| `verifiedIdentity` (record and result) | `bracketed`, `claimed`. Absent: not said. A reader takes another word as not said. |
| `windows[].state` | `active`; `idle` (nothing used since the last reset: no period runs, `resetsAt` is `null`); `inapplicable` (the plan has no such meter) |
| `windows[].cadence.kind` | `rolling`, `fixed`, `calendar_month`, `steady` |
| `windows[].refusal` | Only while the provider refuses use: `limit_reached`, `five_hour_limit`, `weekly_limit`, `out_of_credits`, `spend_limit_reached`, `plan_not_eligible`, `other`. A reader takes another word as `other`. |
| `checks[].failureStage` | Where asking failed: `start`, `timeout`, `parse`, `identity`, ... |
| `conflict` (result) | `capture_regression`, `conflicting_values` |
| `windows[].level` (result) | `none`, `green`, `amber`, `red`, `crimson` |
| `windows[].pace.verdict` (result) | `ahead`, `on_pace`, `spare` |
| `blocker.window`, `blocker.also` (result) | `five_hour`, `weekly` |
| `blocker.reason` (result) | `full`, `refused` |

Claude's `five_hour` (18000 s) and `weekly` (604800 s) meters, the models' own weeks included, are
`fixed`. Every writer uses that: a cadence is part of what makes two observations one meter.

## Selecting

For one seat, product, time and maximum age:

1. **What counts.** Records of that seat and product. Observations and checks at most five seconds
   ahead of the reader's clock.
2. **Meters** are apart by id, scope, cadence, unit and currency. Within one, observations are one
   period when they share the issuer's `periodId`, or else when their resets are at most five
   seconds after the earliest of them. A period is over when its earliest reset is, and takes all
   its observations with it.
3. **No known reset** on a running meter: shown (`displayOnly`) while it is younger than the
   maximum age and than five minutes, and only when no period with a known end is left.
4. **Which period:** the one with the newest observation.
5. **Which observation:** the newest one with `timeBasis: source` against the newest `capture`.
   The dated one wins unless the capture is later. A later capture wins if it shows more use or a
   refusal. If it shows less use of an accumulating meter (`fixed`, `calendar_month`), the dated
   one wins and the result says `capture_regression`. For the product `claude` the dated one also
   wins over a capture at most 60 seconds later. Otherwise the later capture wins.
6. **Ties** at one moment go by source (`subscription_api`, `provider_api`, `status_line`,
   `claude_code`, `codex_sessions`, `antigravity_cli`, then by name), then to more use (`used`, or
   `limit` less `remaining`), then to less `remaining`, then to a refusal, then by the entry's JSON
   text with sorted members. A quantity that is not known comes after every one that is, so that
   any number of entries have one order. Two observations of one source and moment that differ are
   `conflicting_values`.
7. **Balances:** the newest, and no regression rule, since a top-up lowers what is used.
8. **Checks:** the latest per source, in source-name order. At one moment a failure goes before a
   success, in the order `busy`, `access_denied`, `no_sign_in`, `no_plan`, `invalid_response`,
   `offline`, `unsupported`, `unavailable`, `empty`, `in_progress`, `ok`. Another program's
   `access_denied` and `no_sign_in` do not count.
9. **Busy deadlines:** `nextTryAt` counts for at most ten minutes from its check when another
   program wrote it, and seven days in the reader's own record. A later `ok` of the same source
   ends it, though another program's `ok` does not end the reader's own. A check shows the latest
   deadline in force for its source.

The answer never blends observations, never extends a time on a re-read, and never infers a full
allowance from a passed reset. The order of the records never changes it.

A program asks a provider only when no busy deadline covers that source (or the whole
`quota_domain`), a manual refresh included.

## What the selected meters mean

The result says it, so that no program works it out again and two never disagree. All of it is of
the selected windows at `asOf`. A period that is over and an observation more than five seconds
ahead are not selected, so nothing is said of them. One at most five seconds ahead counts as made
at `asOf`.

Every comparison is exact: of the quantities as the decimals they are written as, whatever the limit,
and of instants to the nanosecond. 9.95 of 10 is 99.5 percent. 99.4999999999999999 of 100 is less.

1. **Percent used** is `used`, or `limit` less `remaining`, out of `limit`. The unit `percent` has
   the limit 100 when none is given. A limit of zero is 100 percent used. There is none without a
   limit or a use, with `unlimited`, or for an `inapplicable` meter.
2. **`level`**: `green` under 50 percent, `amber` from 50, `red` from 80, `crimson` from what rounds
   to 95 (94.5). `none` without a percent, and for a `stale` value.
3. **`pace.elapsed`** is how much of the period has gone, in percent:
   `(seconds - (resetsAt - asOf)) * 100 / seconds`, held between 0 and 100, for the cadences
   `rolling` and `fixed`. It is given as the nearest double. There is no `pace` for a `stale` value,
   without a known reset, or for a calendar month or a steady meter.
4. **`pace.verdict`** compares the percent used with `elapsed`: more than 10 points over it is
   `ahead`, more than 10 under it `spare`, else `on_pace`. It is absent without a percent, for one
   that rounds to 100 or more, and while `elapsed` is under 1.
5. **`blocker`** is the main limit that stops the seat: `five_hour` or `weekly` with the scope `all`,
   either used up (`full`: the percent rounds to 100 or more) or refused by the provider
   (`refused`). A model's or a group's own limit stops no more than that model or group and is not
   one. When both stop the seat it is the one that resets last (an unknown reset is last, and a tie
   is the week's), and `also` names the other. `null`: none, as far as is known.
6. **A `stale` reading** still gives a blocker, marked `freshness: "stale"`, when its reset is known
   and the meter accumulates (`fixed`, `calendar_month`): what was full stays full until then. Any
   other old reading gives none.

With the same reading, more use is never a lower level or a slower pace and never lifts a blocker,
and the passing of time never brings one about.

## Fixtures

- `identity.json`: `vectors`, `pairs`, `refused` (never a key), `publishing` (a key only with what
  the vendor requires), `local`, `named`, `keys` (the grammar), `bracket`.
- `selection.json`: `cases` (every order of `inputs` gives `expected`, complete but for `level`,
  `pace` and `blocker`, which it predates) and `pools` (the same).
- `verdicts.json`: `cases` for those three. Each is one record's `windows`, and `expected` has the
  members `id`, `scope`, `level` and `pace` of every selected window, and `blocker`.
- `subscription.json`: `cases` (`expected` complete, or `error`), `combined`, `legacy`.

`crates/agent-usage-model/tests/v2_*.rs` and `subscriptions.rs` run all of them. Every name, id
and number in them is invented.
