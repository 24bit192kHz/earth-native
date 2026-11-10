# Plan 013: The asset builders' downloads have a size limit, a deadline and leave no partial file

> **Executor instructions**: Follow this plan step by step. Run every
> verification command and confirm the expected result before moving to the
> next step. If anything in the "STOP conditions" section occurs, stop and
> report — do not improvise. When done, update the status row for this plan
> in `plans/README.md` — unless a reviewer dispatched you and told you they
> maintain the index.
>
> **Drift check (run first)**: `git diff --stat 5276140..HEAD -- pipeline/gazetteer.py pipeline/body_maps.py tools/s2-fetch`
> must print nothing. If it prints a file, compare the "Current state"
> excerpts with the live code; on a mismatch, STOP.

## Status

- **Priority**: P3
- **Effort**: S
- **Risk**: LOW (one-off build tools, not the running service)
- **Depends on**: none (Step 4 touches the CI test line if plan 002 landed)
- **Category**: security + tech-debt
- **Planned at**: commit `5276140`, 2026-11-10

## Why this matters

The weather service's own downloader (`pipeline/data_pipeline.py`
`download` and `download_to_file`) enforces a byte limit and an overall
deadline, and never leaves a half-written file. The one-off asset builders
each carry their own copy without those guards: `gazetteer.py` reads a whole
response into memory with no limit, `body_maps.py` streams to disk with no
limit and no clean-up on failure, and `tools/s2-fetch` writes through a file
handle it never closes. A stalled or misbehaving server can fill memory or
disk, and an interrupted run can leave a `.part` file. The builders keep
their own request headers on purpose (some hosts refuse unknown clients), so
this plan adds the guards in place instead of merging the functions.

## Current state

- `pipeline/gazetteer.py` line 49:

  ```python
  def fetch(raw: Path, name: str) -> Path:
      path = raw / name
      if path.exists():
          return path
      raw.mkdir(parents=True, exist_ok=True)
      for attempt in range(4):
          try:
              with urlopen(Request(DOWNLOADS[name], headers={"User-Agent": USER_AGENT}), timeout=120) as response:
                  data = response.read()
              break
          except OSError as error:
              if attempt == 3:
                  raise
              print(f"  retry {name}: {error}", file=sys.stderr, flush=True)
              time.sleep(3 + 5 * attempt)
      tmp = path.with_suffix(path.suffix + ".tmp")
      tmp.write_bytes(data)
      tmp.replace(path)
      return path
  ```

  Its sources are eight small files (GeoNames lists, Natural Earth GeoJSON);
  the largest is tens of megabytes. The module already imports `os`, `sys`,
  `time`, `Path`, and `Request, urlopen` from `urllib.request`.

- `pipeline/body_maps.py` line 190:

  ```python
  def fetch(url, path):
      if path.is_file() and path.stat().st_size > 0:
          return path
      temporary = path.with_suffix(path.suffix + ".part")
      request = urllib.request.Request(url, headers={"User-Agent": "Mozilla/5.0"})
      with urllib.request.urlopen(request, timeout=600) as response, open(temporary, "wb") as handle:
          while chunk := response.read(1 << 20):
              handle.write(chunk)
      temporary.replace(path)
      return path
  ```

  The largest source map it has fetched so far is 0.36 GB. The module
  imports `os` and `urllib.request` but not `time`.

- `tools/s2-fetch` (Python, no file extension), inside `get(rc)`:

  ```python
                  data = urllib.request.urlopen(req, timeout=60).read()
                  tmp = f"{a.out}/{r}/{c}.jpg.part"
                  open(tmp, "wb").write(data); os.rename(tmp, f"{a.out}/{r}/{c}.jpg")
  ```

- The pattern to match, `pipeline/data_pipeline.py` `download_to_file` (line 217):

  ```python
      try:
          with urlopen(request, timeout=60) as response, open(temporary, "wb") as stream:
              total = 0
              for chunk in _read_until(response, None, deadline):
                  total += len(chunk)
                  if total > limit:
                      raise ValueError("download exceeds size limit")
                  stream.write(chunk)
              stream.flush()
              os.fsync(stream.fileno())
          os.replace(temporary, path)
      finally:
          temporary.unlink(missing_ok=True)
  ```

- Test pattern, `pipeline/test_data_pipeline.py` line 559:

  ```python
      def test_download_still_enforces_its_size_limit(self):
          response = io.BytesIO(b"x" * 3_000_000)
          response.status, response.headers = 200, {}
          with patch("data_pipeline.urlopen", return_value=response):
              with self.assertRaisesRegex(ValueError, "size limit"):
                  pipeline.download("https://test.invalid/", limit=2_500_000)
  ```

## Commands you will need

Set once: `PY=~/.local/share/earth-native/venv/bin/python` (never
`pip install` into it). Run inside `pipeline/`, always with `-B`.

| Purpose | Command | Expected on success |
|---|---|---|
| New tests | `$PY -B -m unittest test_fetch_bounds` | `Ran 4 tests` … `OK` |
| Tool syntax | `$PY -B -c "import ast; ast.parse(open('../tools/s2-fetch').read())"` | no output |
| Existing tests | `$PY -B -m unittest test_data_pipeline` | `OK` |

## Scope

**In scope** (the only files you should modify):
- `pipeline/gazetteer.py` — `fetch` and two new constants
- `pipeline/body_maps.py` — `fetch`, two new constants, `import time`
- `tools/s2-fetch` — the one line that writes the tile
- `pipeline/test_fetch_bounds.py` (create)
- `.github/workflows/ci.yml` and `tools/check` — only to add the new test
  module to an existing list of pipeline test modules (Step 4)

**Out of scope** (do NOT touch):
- `pipeline/data_pipeline.py` and the modules the weather service imports
  (`cloud_detail.py`, `cloud_veil.py`, `cloud_wind.py`, `snow_cover.py`).
- Request headers, retry counts and sleep times of the builders.
- Running any builder (`gazetteer.py`, `body_maps.py`, `s2-fetch`): they
  download gigabytes and `body_maps.py` needs up to 10 GB of RAM.

## Git workflow

- Branch: `advisor/013-bounded-asset-downloads`
- One commit, message: `Builders: downloads have a size limit, a deadline and no partial files`
- Do NOT push or open a PR.

## Steps

### Step 1: `pipeline/gazetteer.py`

Add below `USER_AGENT`:

```python
FETCH_LIMIT = 500_000_000   # the largest source is tens of megabytes
```

In `fetch`, replace `data = response.read()` by:

```python
                data = response.read(FETCH_LIMIT + 1)
                if len(data) > FETCH_LIMIT:
                    raise ValueError(f"{name} exceeds the download size limit")
```

and replace the three lines from `tmp = ...` to `tmp.replace(path)` by:

```python
    tmp = path.with_suffix(path.suffix + ".tmp")
    try:
        with open(tmp, "wb") as handle:
            handle.write(data)
            handle.flush()
            os.fsync(handle.fileno())
        tmp.replace(path)
    finally:
        tmp.unlink(missing_ok=True)
```

(`ValueError` is not an `OSError`, so an oversized file is not retried.)

### Step 2: `pipeline/body_maps.py`

Add `import time` to the imports (alphabetical position, after `import sys`)
and above `fetch`:

```python
FETCH_LIMIT = 4_000_000_000        # the largest source map so far is 0.36 GB
FETCH_DEADLINE_SECONDS = 6 * 3600
```

Replace `fetch` by:

```python
def fetch(url, path, limit=FETCH_LIMIT, deadline_seconds=FETCH_DEADLINE_SECONDS):
    if path.is_file() and path.stat().st_size > 0:
        return path
    temporary = path.with_suffix(path.suffix + ".part")
    request = urllib.request.Request(url, headers={"User-Agent": "Mozilla/5.0"})
    deadline = time.monotonic() + deadline_seconds
    try:
        with urllib.request.urlopen(request, timeout=600) as response, open(temporary, "wb") as handle:
            total = 0
            while chunk := response.read(1 << 20):
                total += len(chunk)
                if total > limit:
                    raise ValueError("download exceeds size limit")
                if time.monotonic() > deadline:
                    raise TimeoutError("download exceeded its deadline")
                handle.write(chunk)
            handle.flush()
            os.fsync(handle.fileno())
        temporary.replace(path)
    finally:
        temporary.unlink(missing_ok=True)
    return path
```

### Step 3: `tools/s2-fetch`

Replace `open(tmp, "wb").write(data); os.rename(tmp, f"{a.out}/{r}/{c}.jpg")` by:

```python
                with open(tmp, "wb") as handle:
                    handle.write(data)
                os.rename(tmp, f"{a.out}/{r}/{c}.jpg")
```

keeping the surrounding indentation.

**Verify** (in `pipeline/`): `$PY -B -c "import ast; ast.parse(open('../tools/s2-fetch').read())"` → no output

### Step 4: Tests

Create `pipeline/test_fetch_bounds.py` with one `unittest.TestCase` class
`FetchBounds` and four tests. Use `tempfile.TemporaryDirectory()` and
`unittest.mock.patch`; a fake response is `io.BytesIO(b"x" * n)` (it works
as a context manager and has `read`).

1. `test_gazetteer_refuses_an_oversized_file` — patch `gazetteer.urlopen` to
   return `io.BytesIO(b"x" * 100)` and `gazetteer.FETCH_LIMIT` to `50`; call
   `gazetteer.fetch(Path(directory), "countryInfo.txt")`; expect
   `ValueError`; assert the directory is empty afterwards.
2. `test_gazetteer_writes_the_whole_file` — same with the limit at `1000`;
   assert the returned path's bytes equal `b"x" * 100` and no `.tmp` remains.
3. `test_body_maps_refuses_an_oversized_file` — patch
   `body_maps.urllib.request.urlopen` to return `io.BytesIO(b"x" * 3_000_000)`;
   call `body_maps.fetch("https://test.invalid/a.tif", Path(directory) / "a.tif", limit=2_000_000)`;
   expect `ValueError`; assert the directory is empty (no `.part`).
4. `test_body_maps_stops_at_its_deadline` — patch `body_maps.urllib.request.urlopen`
   as in 3 and `body_maps.time.monotonic` with a counter that advances 100
   on every call (`side_effect=lambda: clock.__setitem__(0, clock[0] + 100) or clock[0]`
   with `clock = [0.0]`); call `fetch(..., deadline_seconds=150)`; expect
   `TimeoutError`; assert the directory is empty.

If a list of pipeline test modules exists in `.github/workflows/ci.yml`
(the line starting `run: python -m unittest -v test_data_pipeline`) and it
already names more than one module, append ` test_fetch_bounds` to it; do
the same in `tools/check` if that file exists and lists the modules. If the
CI line still names only `test_data_pipeline`, leave it (plan 002 owns that
change) and say so in your report.

**Verify** (in `pipeline/`): `$PY -B -m unittest test_fetch_bounds` → `Ran 4 tests` … `OK`
**Verify** (in `pipeline/`): `$PY -B -m unittest test_data_pipeline 2>&1 | tail -1` → `OK`

## Test plan

Four new tests in `pipeline/test_fetch_bounds.py` (Step 4): the size limit
and the happy path of the gazetteer fetch; the size limit and the deadline
of the body-map fetch; each failure case also asserts no partial file stays.

## Done criteria

- [ ] In `pipeline/`: `$PY -B -m unittest test_fetch_bounds` reports `Ran 4 tests` and `OK`
- [ ] In `pipeline/`: `$PY -B -m unittest test_data_pipeline` still reports `OK`
- [ ] `grep -c "FETCH_LIMIT" pipeline/gazetteer.py pipeline/body_maps.py` shows at least 2 in each file
- [ ] `grep -c 'open(tmp, "wb").write(data)' tools/s2-fetch` prints `0`
- [ ] No builder was run; nothing under `~/.local/share/earth-native/` changed
- [ ] `git status --short` lists only in-scope files and `plans/README.md`
- [ ] `plans/README.md` status row updated

## STOP conditions

Stop and report back (do not improvise) if:

- Either `fetch` differs from its excerpt.
- Importing `body_maps` or `gazetteer` in the test needs a package the
  Python at `$PY` lacks (report the import error; do not install).
- A test can only pass by changing headers, retries or sleeps.

## Maintenance notes

- `pipeline/cloud_climatology.py`, `cloud_detail.py` and `cloud_veil.py`
  also call `urlopen` directly, for small images with a per-request timeout.
  They were left alone: two of them run inside the hourly weather job, where
  a change needs a test run against the live sources.
- If a future source map is larger than 4 GB, raise `FETCH_LIMIT` in
  `body_maps.py` together with the note beside it.
