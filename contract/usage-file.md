# The usage file: what cl_audit's agent writes for other tools to read

Status: version 1 of the contract, written against cl_audit main (`fe0dcc47`). The test cases that go with it are in
`Contract/cases/` (see `Contract/README.md`); `Checks/run.sh contract` runs them against cl_audit's own Swift code.

## What this is for

cl_audit's background agent already reads each profile's Claude usage (the 5-hour limit, the week, a model's own week,
credits) and keeps it up to date in a small file per profile. The Dock tile and the widget read those files. Other local
tools (a spend board, a provider-usage tool, an editor) can read the same files instead of asking Anthropic again, and can
check their own Claude reader against the test cases.

This page says which file, who writes it, when it changes, what each field means, when its numbers are too old to
trust, and what a reader must and must not do. Anything not on this page is not promised.

## 1. Where the file is

One file per profile, in the agent's folder:

```
~/Library/Application Support/usage-n-uf/status/<profile-id>.json
```

- `<profile-id>` is the profile's id in `accounts.json`: a short id (letters, digits and `-`, like `main` or `work-2`).
  Treat it as opaque. A reader that wants every profile lists the folder. Files ending in `.json` only:
  `<profile-id>.prev` (the previous account's numbers, kept by the app) is not part of the contract.
- A status file may vanish: when a profile is removed, the app or the agent deletes its file (and its `.prev`), with no
  notification. A missing file means there is no such profile now; a reader drops it and does not keep its last numbers.
- The file is plain UTF-8 JSON, one object. Keys are sorted. Dates are numbers: seconds since 1970-01-01 UTC (a JSON number,
  possibly with a fraction), never text.
- It is normally `rw-r--r--` (0644), inside `~/Library`, which is private to you (0700): any process running as you can
  read it. See section 9.

Optional, for liveness only:

```
~/Library/Application Support/usage-n-uf/agent.json
```

holds `pid`, `started`, `beat` and `pausedUntil` among other keys. The agent rewrites `beat` every 30 seconds. The agent is
alive when `beat` is under 90 seconds old and `pid` exists. A reader that wants to say "the agent is not running" may use
exactly that. All other keys in `agent.json` are not part of the contract.

## 2. Who writes it, and when

- Only the agent (cl_audit's background process, in its reading loop) writes a status file. Readers never write it.
- A write is atomic: the new bytes go to a temporary file and replace the old one (`Data.write(.atomic)`), so a reader
  sees the old file or the new one, never half of one. A reader needs no lock and must not take one.
- The agent writes whenever the encoded bytes change, and also after a read answer or a refresh asked for, even when
  nothing changed. A write can come at any time; no cadence is promised. The time the numbers were read is `updatedAt`,
  not the file's modification time.
- After a write the agent posts a distributed notification, `local.usage-n-uf.status-changed`, with the profile id as
  its object. A reader may listen to it (`DistributedNotificationCenter`) to avoid polling the folder, but must still
  read the file: the notification carries no data and may be missed.
- The agent reads each profile's usage every `pollMinutes` minutes (default 5; a profile may set 1 to 60), and sooner after
  a refresh. That sets how old numbers get (section 5), not when the file is written.

## 3. Shape detection and versions

The status file has **no version key**. A reader decides whether a file is a status record like this:

1. it is a JSON object, and
2. it has a string `state`.

No `state`: not a record, ignore the file. Every other key is optional. The shape only ever gains optional keys (they are
left out when empty), so a reader written today keeps working if it ignores keys it does not know. A reader must not fail
on an unknown key, an unknown `state` word, or a number that is missing. A key that is present but of another type than
documented here is treated as absent (cl_audit itself refuses the whole file for a wrongly typed key; a lenient reader
may skip just that key).

A future `contract` key is proposed in section 11.

## 4. Fields

Every field except `state` may be missing. **Missing means unknown, never zero and never "no".** In particular a
missing `fiveHour` is not 0% and a missing `weekly` is not 0%.

### 4.1 State

| Key | Type | Meaning |
|---|---|---|
| `state` | string, required | What the last read ended in. One of: `idle` (nothing read yet), `ok`, `noLogin` (signed out), `expired` (the sign-in ran out), `denied` (the Keychain read was refused), `unreadable` (a sign-in in a form the agent cannot read), `rateLimited` (Anthropic said busy, 429), `noPlan` (signed in, but the account has no Claude plan: ended or never had one), or `failed("<reason>")` such as `failed("HTTP 500")`, `failed("unexpected reply")`, `failed("offline")`. Treat any other word like `failed`. |
| `updatedAt` | seconds since 1970 | When the numbers below were read. This is the only time to judge age by. Absent when nothing was ever read. |
| `nextTry` | seconds since 1970 | When the agent will next try to read. Absent: not known. |
| `problem` | string | Why the last read failed, in cl_audit's words. Not part of the contract (section 9). |

`state` is about the last attempt; the numbers may still be from an earlier good read (they keep their own age,
`updatedAt`). A busy or failed read keeps the last numbers.

### 4.2 Windows

| Key | Type | Meaning |
|---|---|---|
| `fiveHour` | number | Percent of the 5-hour limit used. 0 to 100 normally; a value above 100 (up to 1000) is kept as sent. Values outside 0...1000 are dropped by cl_audit as unreadable. |
| `fiveHourResets` | seconds since 1970 | When the 5-hour window resets. Absent with `fiveHour` 0 when the window is idle (see below). |
| `weekly` | number | Percent of the week used. The Claude "Week" limit is Anthropic's `seven_day`. |
| `weeklyResets` | seconds since 1970 | When the week resets. |
| `noFiveHour` | bool | true: the plan has no 5-hour limit at all (Ultra, for example). `fiveHour` is then absent and a reader should not show a 5-hour row. Absent or false: the plan has a 5-hour window. |
| `scoped` | array | A model's own weekly limit (for example Fable), one entry per model: `{ "name": string, "percent": number?, "resets": seconds? }`. Entries keep Anthropic's order. Same rules as `weekly`. |
| `plan` | string | The plan's name in cl_audit's words (for example `Max`, `Pro`, `Ultra`, `Team`). Capitalisation is not fixed (some records say `team`): compare case-insensitively and do not rely on the word. |
| `source` | string | Where the numbers came from (`Anthropic`, or Claude Code's own report). Not part of the contract. |

Window meaning, exactly:

- **5-hour window.** A rolling limit that starts with the first message and resets 5 hours later. While nothing has
  been sent since the last reset the window is idle: Anthropic reports no number and no reset. cl_audit then writes
  `fiveHour` 0 with no `fiveHourResets` (only when it is sure the plan has a 5-hour window, that is, Claude Code lists a
  session limit). A reader treats "0 and no reset" as an idle window with nothing used.
- **Week.** `weekly` is the all-models weekly limit (Anthropic's `seven_day`), with its own reset time.
- **Scoped weeks.** A model's own weekly limit sits beside the week, not inside it; a scoped percent is a different
  limit, not a part of `weekly`.
- **Reset passed.** A limit whose reset time is not in the future no longer describes anything: its percent is from
  the last window. A reader must treat a number whose reset has passed as unknown (cl_audit's `Freshness.current`
  drops both the percent and the reset). A reset exactly equal to the current second counts as passed. A number with no
  reset time stays (idle 5-hour is 0 with no reset).
- **Full.** A limit is full when its percent, rounded to a whole number (half away from zero), is 100 or more (99.5 is
  full, 99.4 is not).
  A full limit counts only while its reset is ahead (or unknown) and, to act on it (banner, alert), only when the
  numbers are fresh (section 5). A number older than fresh is "last known": show it, do not act on it.
- **Which limit holds a profile back.** When both windows are full, the one that resets last holds it back; a tie goes to the
  week; an unknown reset counts as the last.

### 4.3 Credits

`credits`: `{ "enabled": bool, "used": number?, "cap": number?, "currency": string?, "out": bool }` (it also carries
`spentAt`, when the agent last saw the amount go up; not part of the contract).

- Amounts are in whole currency units (4.2 means 4.20 USD), already converted from Anthropic's minor units
  (`amount_minor` / 10^`exponent`; the `extra_usage` form uses `decimal_places` and is only converted when
  `decimal_places` is a whole number from 0 to 6 and the currency agrees).
- `enabled` false: the account's usage credits are off.
- `out` true: out of credits (Anthropic's `disabled_reason` of `out_of_credits`, or the monthly limit was reached).
- An absent `used` or `cap` is unknown, never 0.
- `creditsAt` (a key of the record, beside `credits`; seconds since 1970): when the credits were read. Credits read
  longer ago than the grey threshold (section 5) are old. Absent: not judged.

### 4.4 Whose numbers they are (seat identity)

Usage limits belong to a **seat**: one account id plus one organisation id. One login can hold more than one seat (a
personal plan and a Team plan have the same account id and different organisation ids); they have separate limits.

| Key | Type | Meaning |
|---|---|---|
| `numbersAccount` | string | The id of the account the numbers were read for. Absent: not known. |
| `numbersOrganization` | string | That account's organisation id. Only ever present together with `numbersAccount`. Absent: not known (never "none"). |
| `numbersOwner` | string | The address of that account (see section 9). |
| `ownerUnconfirmed` | bool | true: the account could not be confirmed (the lookup for the token keeps failing). The numbers are shown as read, with their age, but a reader must never call a limit full, alert on it, or compare it with another account's. |

Rules for readers that count or merge profiles:

- The **seat key** is `lowercase(account) + "/" + lowercase(organisation or "")`. Compare ids case-insensitively and
  never anything else; compare `numbersAccount` and `numbersOrganization`, never an address, when ids exist.
- Several profiles on one seat show the same limits. Count the seat once. (cl_audit's capacity view groups profiles by this
  key; a profile that records no organisation joins the one group that has its account id when there is exactly one such
  group; two groups with that account id leave it on its own.)
- A profile with no `numbersAccount` is its own account; never merge it with another.
- Personal plan plus Team plan on one login are two seats.
- Do not use the profile id, the profile's name, or its folder to tell accounts apart.
- Compare addresses only when an id is missing on a side, and then case-insensitively.

`resolved` (the account answer) and the other account fields are explained in section 9; they are not part of the contract.

### 4.5 Other optional fields, not part of the contract

`loginEmail`, `expectedEmail`, `renewNote`, `renewing`, `offersWeekResets`, `resolved`, `waiting`, `claudeStatus`,
`limitMarks`, `noPlanSince`, and `spentAt` inside `credits`. A reader may ignore all of these. See section 9.

## 5. How old is too old

All ages are measured from `updatedAt` to the reader's current time, with the profile's read interval (`pollMinutes`, 1 to 60
minutes, default 5). The interval is the one thing this contract promises from `accounts.json`: the profile's
`accounts[].id` (the same id as the file's name) and `accounts[].pollMinutes`. A reader without `accounts.json`, or whose
profile has no `pollMinutes`, uses 5:

| Name | Rule | Default (5 min) |
|---|---|---|
| fresh | `max(pollMinutes, 5) * 60 + 60` seconds | 360 s |
| last known | older than fresh: the numbers are still shown, but only as the last known | |
| grey | older than `max(3 * pollMinutes, 30)` minutes | 1800 s |

Examples: interval 10 gives fresh 660 s, grey 1800 s; interval 15 gives 960 s and 2700 s; interval 20 gives 1260 s and
3600 s.

A reader that does not know the profile's interval uses the default (360 s and 1800 s); it is then at most a few minutes too
quick to grey a profile that reads rarely.

What a reader does with each state:

- Fresh: show; may act (a full limit may alert).
- Last known (older than fresh, not yet grey): show with the age, do not act on a full limit, show no "full" state for an
  old full number (the full limit is left out; the other number stays).
- Grey: show as last known, drawn grey.
- A limit whose reset has passed: show nothing for it (section 4.2).
- `state` of `expired`, `noLogin` or `noPlan`: show no numbers, even if they were read a moment ago (they return
  after the next good read). For `noPlan`, also no plan name.
- `ownerUnconfirmed` true: show numbers with their age; a full limit is left out (never shown as full, never acted on).
- Credits older than the grey threshold are old.

A stopped agent leaves the file as it was. A reader that wants to say "not updating" uses the age above, and may use
`agent.json`'s `beat` to say why.

## 6. Pace (optional for readers)

cl_audit works out a pace from its own log of readings: the rate of rise of a limit per hour by a least-squares line over
the readings of the last 5 hours (the 5-hour limit) or the last 24 hours (the week), and from it the percent expected at the reset and when the limit would fill. The rules (at least 3
readings; the newest at most 30 minutes old; a span of at least 15 minutes for the 5-hour window and 3 hours for the
week; not already full; the reset ahead; only readings of the same window) are in the test cases (`pace.compute`,
`pace.holds`). The pace itself is written in `limitMarks`, which is not part of the contract; a reader that wants a pace
works it out from its own log with those rules.

## 7. Reader rules

A reader of the usage file:

1. Opens it read-only. Never writes, renames, moves or deletes it, and never writes beside it in the same folder.
2. Does not lock it. The agent writes atomically; read the whole file once and parse it. If the parse fails (the rare
   moment between two writes on a file system that is not atomic), keep the previous value and try again at the next
   notification or after a few seconds.
3. Ignores keys it does not know and states it does not know.
4. Treats a missing number as unknown, never 0, and never lets an unknown number show as "no limit used".
5. Judges age by `updatedAt`, never by the file's modification time.
6. Does not ask Anthropic for the same numbers while the file is fresh. It reads the file; it asks Anthropic only if the file is
   absent or too old for its purpose.
7. Never copies a status file's contents anywhere else (a log, a cloud service) without the owner's say-so, since the file
   holds addresses (section 9).
8. Does not read the agent's secrets (the Claude Code sign-in in the Keychain) to improve on the file. The file never holds a
   token.

## 8. No secrets

The status file holds no access token, refresh token, API key, password or cookie. The agent keeps the sign-in itself in memory
and in the Keychain item Claude Code owns; the record's own type documents it as "No secrets". It holds ids and addresses
(section 9), numbers and states.

## 9. Not part of the contract

These are in the file today. Do not depend on them; they may change without notice, and most are private to the person.

**Raw email addresses.** cl_audit's "Show emails" setting hides addresses on screen, but it does not change this file.
These keys always hold the real address, in clear text, in a file any process running as you can read (0644, under
`~/Library`, which is 0700):

- `loginEmail` (the address of the sign-in Claude Code is on) and `expectedEmail` (the address the profile's folder names),
- `numbersOwner` (the address of the account the numbers were read for),
- `resolved.email`, `resolved.numbersFor` (an address, or `account <first 8 chars of the id>`), and `resolved.codeName`.

`numbersOwner` is the only address-bearing key a reader may use, and only to show to the person themself (never to log or to
send away); use `numbersAccount` and `numbersOrganization` to identify a seat. If a third party must not see addresses, it
must not read these files, or must drop those keys on read. Changing cl_audit to write hashed or masked addresses, or to
write a second, address-free file, is a separate decision; it is not done here.

**Free text and private details.** `problem`, `renewNote`, `resolved.line`, `plan` capitalisation and wording, `source`,
the exact `state` text after `failed(`, `waiting[]` (the session, the folder's last name, the reason and time of each Claude Code
session waiting on the person), `limitMarks` (pace data with the model or project that caused a jump), `claudeStatus`
(cl_audit's copy of status.claude.com, which a reader should fetch itself or take from the test cases), `offersWeekResets`,
`renewing`, `noPlanSince`, and the rest of `resolved` (`account`, `fromApp`, `differs`, `lit`, `readStale`,
`switchWaits`, `codeAccount`, `codeOrganization`, `codeUsageLine`, `splitLine`, `clash`, `clashID`, `recordTooLarge`, `at`):
these belong to cl_audit's own screens and may change shape. (`resolved.readStale` true means the folder signed in
to another account since the numbers were read; cl_audit then shows nothing. A reader that wants to be exactly as careful
may honour it, but it is not promised.)

**Other files in the folder.**
- `accounts.json`: the profile list with names, folder paths, addresses and settings. Private. Only `accounts[].id` and
  `accounts[].pollMinutes` are promised (section 5, for the age rules); everything else in it, names included, is not.
- `capacity.json`: the drawn frames of the Capacity widget. A derived view with its own `version` key and mode 0600; it
  hides addresses when "Show emails" is off. Not part of this contract.
- `widget.json`, `status/<id>.prev`, and any other file: not part of the contract.

**File mode.** The file's mode (0644 today) and the folder's location under Application Support are today's behaviour. A
tool should find the folder from this page, not from the app's bundle.

## 10. Test cases

`Contract/cases/*.json` holds the rules above as input and expected output, for a reader written in any language: usage
reply parsing, plan facts, seat identity and counting, full/stale/pace verdicts, backoff timing and the Claude status feed.
`Checks/run.sh contract` runs each case through cl_audit's own functions. A foreign reader passes when it gives the same
answers. `Contract/README.md` explains the format.

Two strengths of case. The **normative** ones (`usage.json`, `profile.json`, `verdicts.json`, and the seat cases of
`seats.json`) are the rules for reading Anthropic's replies and this file: a reader that disagrees is wrong. The
**informative** ones (`backoff.json`, `status.json`, and the `reader.script` cases) are cl_audit's own policy for when it
asks again, how it holds a reading and what it says about Claude's status feed: a reader may do otherwise on purpose.
cl_audit's own wording (the sentences it writes about a problem, the text after `failed(`) is not pinned by any case.

## 11. Future (proposed, not implemented)

- **A `contract` key.** An integer in each status file (`"contract": 1`) that changes only when a documented rule
  changes incompatibly. A reader that sees a higher number than it knows should say so and stop trusting numbers. Until
  then readers detect shape as in section 3.
- **An address-free copy.** A second file, or a documented set of keys, that holds only what this contract calls
  contract (state, numbers, resets, ages, seat ids, plan), no addresses and no free text, readable by tools that must
  not see the person's addresses. (Only that address-free copy would be readable by others; if the full record were
  ever moved to mode 0600, that would be a separate decision.)
- **A seat key field.** Writing the seat key itself (`seat`: `"<account>/<organisation>"`, lower case) so a reader
  need not rebuild it.
- **`updatedAt` for each window.** Today one time stands for both windows and the scoped weeks.
