# Plan 006: The control socket's JSON protocol is written down, and a test fails when a command is added without documenting it

> **Executor instructions**: Follow this plan step by step. Run every
> verification command and confirm the expected result before moving to the
> next step. If anything in the "STOP conditions" section occurs, stop and
> report — do not improvise. When done, update the status row for this plan
> in `plans/README.md` — unless a reviewer dispatched you and told you they
> maintain the index.
>
> **Prerequisite check (run first)**: `git status --short -- src/wayland/control.rs`
> must print nothing. If it lists the file, the maintainer's working tree is
> not committed yet: STOP and report "working tree not committed".
>
> **Drift check**: compare the "Current state" excerpts with the live
> `src/wayland/control.rs`; on a mismatch, STOP.

## Status

- **Priority**: P2
- **Effort**: M
- **Risk**: LOW (documentation plus one test; no behaviour change)
- **Depends on**: the maintainer committing the working tree (see `plans/README.md`, "Blocker")
- **Category**: docs + tests
- **Planned at**: commit `5276140` plus the uncommitted working tree of 2026-11-10

## Why this matters

The control panel (`tools/earth-control`), the keyboard shortcuts and any
script drive the wallpaper through a JSON protocol on a Unix socket. The only
description of that protocol is the Rust code that implements it. Six files
point readers to a `SPEC.md` that is not in the repository. Nothing fails
when a command changes shape or a new one appears undocumented. This plan
writes the reference from the code and adds a cheap test that keeps the list
of commands in the document equal to the list in the dispatcher.

## Current state

- `src/wayland/control.rs` — `pub fn handle_json(&mut self, request: &Value) -> Value`
  starts at line 1309 and ends at line 1376. It reads `"cmd"` and an
  optional `"id"` (echoed back in the reply) and dispatches **twelve**
  commands. The shape of the match:

  ```rust
    pub fn handle_json(&mut self, request: &Value) -> Value {
        self.poll_gazetteer();
        let id = request.get("id").cloned().unwrap_or(Value::Null);
        let cmd = request.get("cmd").and_then(Value::as_str).unwrap_or("");
        let mut reply = match cmd {
            "state" => json!({"ok": true, "state": self.state_json()}),
            "text" => match request.get("line").and_then(Value::as_str).map(ipc::Request::parse) {
            ...
            "time" => self.json_time(request),
            "goto" => self.json_goto(request),
            "look_at" => match (num(request, "lat"), num(request, "lon")) {
            ...
            "search" => {
            ...
            "pick" => self.json_pick(request),
            "events" => self.json_events(request),
            "watch" => self.json_watch(request),
            "bookmark" => self.json_bookmark(request),
            "control" => {
            ...
            "subscribe" => fail("subscribe must be the first line of its own connection"),
            other => fail(format!("unknown cmd {other:?}")),
        };
        reply["id"] = id;
        reply
    }
  ```

  The twelve names, exactly: `state`, `text`, `time`, `goto`, `look_at`,
  `search`, `pick`, `events`, `watch`, `bookmark`, `control`, `subscribe`.
  Each top-level arm starts at exactly 12 spaces of indentation.
- Handlers in the same file: `json_time` (line 782), `json_goto` (1014),
  `json_pick` (1143), `json_events` (1379), `json_watch` (1412, with the
  sub-kinds `solar_eclipse` and `lunar_eclipse`), `json_bookmark` (1446, with
  the operations `list`, `save`, `load`, `delete`), `state_json` (search for
  `fn state_json`), `add_subscriber` (1516) and `service_subscribers` (1528).
  Helpers: `num(request, key)` reads a number (line 755), `fail(message)`
  builds `{"ok": false, "error": message}` (line 759).
- `src/main.rs` (accept loop, about line 325): a connection whose first line
  is JSON with `"cmd": "subscribe"` is kept open and receives the state as a
  stream (`"hz"` field, default 10); any other JSON line gets one reply.
  A line that is not JSON is the older text protocol (`src/ipc.rs`).
- The socket is `$XDG_RUNTIME_DIR/earth-native.sock`.
- `tools/control-e2e` line 91 asserts the top-level keys of the state object:
  `unix`, `utc`, `time`, `view`, `camera`, `iss`, `sun`, `moon`, `here`,
  `data`, `perf`.
- References to the missing file:
  - `tools/control-e2e:2` — `"""End-to-end test of the control protocol (SPEC.md) on a private, hidden`
  - `src/events.rs:5-6` — `//! [`Event`], which can be serialised to the JSON shape used by the wire` / `//! protocol (SPEC section 4) with [`Event::to_json`].`
  - also `src/places.rs:4` and `:83`, `tools/earth-control/README.md` and
    `tools/earth-control/shell.qml` (these are **out of scope**, see below).
- The tests module of `control.rs` starts at line 1630 (`#[cfg(test)]`).
  Tests there are plain functions with sentence-like names, for example
  `fn time_runs_pauses_and_comes_back_live()`.
- Other tests in this repo already read source files with `include_str!`
  (for example `src/sky.rs:617`: `let shader = include_str!("../shaders/earth_textured.frag");`).

## Commands you will need

| Purpose | Command | Expected on success |
|---|---|---|
| Build | `cargo build --release --locked` | exit 0 |
| The new test | `cargo test --release --locked every_json_command_is_in_the_protocol_reference` | 1 passed |
| Whole suite | `cargo test --release --locked` | `0 failed` |

## Scope

**In scope** (the only files you should modify):
- `docs/CONTROL.md` (create)
- `src/wayland/control.rs` — add one test to its tests module; no other change
- `tools/control-e2e` — line 2 only (the docstring's reference)
- `src/events.rs` — the doc comment on lines 5-6 only

**Out of scope** (do NOT touch):
- Any behaviour of the protocol. If the code looks wrong, write it down in
  your report; do not fix it.
- `tools/earth-control/*` (the panel; it has the maintainer's uncommitted
  work) and `src/places.rs` — their "SPEC section" notes refer to parts of
  the lost design document that this reference does not replace.
- Running `tools/control-e2e`: it starts a renderer on the GPU.

## Git workflow

- Branch: `advisor/006-control-protocol-reference`
- Two commits are fine (document; test + references). Message style:
  `Control: the JSON protocol's reference, kept equal to the dispatcher by a test`
- Do NOT push or open a PR.

## Steps

### Step 1: Write `docs/CONTROL.md`

Structure (use exactly these heading levels; the test in Step 2 looks for
the `### \`name\`` headings):

```markdown
# Control protocol

## Transport
## Replies
## Commands
### `state`
### `text`
### `time`
### `goto`
### `look_at`
### `search`
### `pick`
### `events`
### `watch`
### `bookmark`
### `control`
### `subscribe`
## The state object
```

Content rules:

- **Transport**: the socket path; one JSON object per line; one reply line
  per request; the optional `id` is echoed; a non-JSON line is the text
  protocol of `earth-native <command>` (point to `src/ipc.rs`).
- **Replies**: every reply has `"ok": true|false`; failures have `"error"`.
- **Each command**: read its handler and write (a) one sentence on what it
  does, (b) a table of request fields — name, type, required or default —
  taken from every `request.get("…")`, `num(request, "…")` and
  `request["…"]` in that handler, (c) the keys of the reply, taken from the
  `json!({...})` expressions it returns, (d) every error string it can
  return through `fail("…")`. For `watch` list its kinds and for `bookmark`
  its operations, each with its own fields.
- **subscribe**: describe it from `src/main.rs` (first line of its own
  connection, `hz`) and `add_subscriber` / `service_subscribers` (the `hz`
  clamp, what is sent on each tick).
- **The state object**: list the top-level keys named in "Current state" and,
  for each, the keys inside it as built by `state_json` and the functions it
  calls.
- Write only what the code shows. Where you cannot determine a type or a
  default from the code, write `(see code: <function>)` instead of guessing.

**Verify**: `grep -c '^### `' docs/CONTROL.md` → `12`

### Step 2: The drift test

Add this test at the end of the tests module in `src/wayland/control.rs`
(inside the final `}` of `mod tests`):

```rust
    /// docs/CONTROL.md has a section for every command the dispatcher knows.
    #[test]
    fn every_json_command_is_in_the_protocol_reference() {
        let source = include_str!("control.rs");
        let start = source.find("pub fn handle_json").expect("the dispatcher");
        let body = &source[start..];
        let body = &body[..body.find("\n    }\n").expect("the dispatcher's end")];
        let reference = include_str!("../../docs/CONTROL.md");
        let mut commands = Vec::new();
        for line in body.lines() {
            // Top-level arms sit at twelve spaces: `            "name" => ...`.
            let Some(rest) = line.strip_prefix("            \"") else { continue };
            let Some((name, tail)) = rest.split_once('"') else { continue };
            if tail.trim_start().starts_with("=>") && name.chars().all(|c| c.is_ascii_lowercase() || c == '_') {
                commands.push(name);
            }
        }
        assert_eq!(commands.len(), 12, "the dispatcher's commands changed: {commands:?}");
        for name in commands {
            assert!(reference.contains(&format!("### `{name}`")), "docs/CONTROL.md has no section for `{name}`");
        }
    }
```

(The extraction was simulated on the live file on 2026-11-10 and yields the
twelve names listed in "Current state".)

**Verify**: `cargo test --release --locked every_json_command_is_in_the_protocol_reference` → `1 passed`
**Verify** (the test can fail): temporarily rename the heading `### \`pick\`` in
`docs/CONTROL.md` to `### \`pick2\``, run the same command → it fails with
`docs/CONTROL.md has no section for \`pick\``; restore the heading and run
again → `1 passed`.

### Step 3: Point the two references at the new file

- `tools/control-e2e` line 2: replace `(SPEC.md)` with `(docs/CONTROL.md)`.
- `src/events.rs` line 6: replace `protocol (SPEC section 4)` with
  `protocol (docs/CONTROL.md, \`events\`)`.

**Verify**: `grep -c "SPEC" tools/control-e2e src/events.rs` → `tools/control-e2e:1` and `src/events.rs:0`
(the one remaining hit in `tools/control-e2e` is the check label
`'state has the SPEC fields'` on line 91; leave it).

### Step 4: Whole suite

**Verify**: `cargo test --release --locked 2>&1 | grep "test result"` → both lines `0 failed`

## Test plan

One new test, `every_json_command_is_in_the_protocol_reference`, in
`src/wayland/control.rs`. It fails when a command is added to or removed
from `handle_json` without the document following, and when the number of
commands changes (the count 12 is asserted so the test is updated on
purpose). Step 2 proves it can fail.

## Done criteria

- [ ] `test -f docs/CONTROL.md` and `grep -c '^### `' docs/CONTROL.md` prints `12`
- [ ] `cargo test --release --locked every_json_command_is_in_the_protocol_reference` reports `1 passed`
- [ ] `cargo test --release --locked` reports `0 failed`
- [ ] `git diff --stat -- src/wayland/control.rs` shows insertions only
- [ ] `git status --short` lists only the four in-scope files and `plans/README.md`
- [ ] `plans/README.md` status row updated

## STOP conditions

Stop and report back (do not improvise) if:

- The prerequisite check lists `src/wayland/control.rs`.
- The dispatcher has a different number of top-level commands than twelve,
  or is not at the lines given.
- While documenting a handler you find behaviour that looks like a bug
  (a field read under two names, a reply without `ok`): finish the document
  describing what the code does, list the finding in your report, change no code.
- More than 15 places in the document end up as `(see code: …)`.

## Maintenance notes

- Reviewer: check three commands of your choice against their handlers; the
  test only guards the list of names, not the field tables.
- The panel's README and QML still cite "SPEC section 5" (panel behaviour)
  and `src/places.rs` cites sections 2 and 3 (place files). That design text
  was never committed. Rewriting those notes belongs with the panel's own
  uncommitted work, by the maintainer.
- A real protocol test still needs a running renderer (`tools/control-e2e`,
  GPU). Running it in CI was considered and left out: CI has no GPU.
