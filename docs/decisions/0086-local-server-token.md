# ADR 0086: Access token for the local server

Status: accepted, implemented (2026-11-26) · extends: 0009 (programs), 0014 (FLOW), 0079 (server mode)

## Context

`flowN6 view` (FLOW Explore, FLOW, FLOW Process, FLOW Acquire, FLOW Identify in the browser)
listens on `127.0.0.1` only and checks `Host`, `Origin` and `Sec-Fetch-Site`. That keeps foreign
web pages and DNS rebinding out, but not other users of the same machine: on a terminal server or
a shared Linux workstation anyone can `curl http://127.0.0.1:<port>/api/...` and read the open
case, start runs or open images with the examiner's rights.

## Decision

- Every start of the local listener makes a random token (256 bit from the operating system's
  random number generator). `Hub::restrict_hosts` sets it together with the host list; without a
  host list (desktop programs, which route in-process; tests) there is no token.
- The URL the program hands out carries it once: `http://127.0.0.1:<port>/?t=<token>` (console,
  `--json` output, the browser it opens). A `GET`/`HEAD` with the right `t` is answered with
  `303 See Other` to the same address without `t` and the cookie
  `flow_t_<port>=<token>; HttpOnly; SameSite=Strict; Path=/` (no `Secure`: plain HTTP on
  loopback). The port is in the name because cookies are not separated by port.
- Every request to the local listener needs the cookie or `Authorization: Bearer <token>`
  (scripts, tests); compared in constant time. Otherwise `401`: JSON under `/api/` and `/media/`,
  a short page telling the user to open the program with the printed address or from FLOW
  everywhere else. A wrong `t` is refused, `t` on a changing request is no way in. Nothing is
  public, not even the static UI.
- Not affected: the desktop programs (in-process, no listener), browser access in server mode
  (own sign-in and sessions, ADR 0079), paired orchestrators (`RemoteUser`, mutual TLS).
- Programs started from another program (FLOW → FLOW Explore, FLOW Process, FLOW Identify via
  `flowN6 view --json`) make their own token and report it in the URL on stdout; the starting
  program opens the browser with it. Answers to the UI (`/api/launcher/open-viewer`, possibly
  forwarded to an orchestrator) contain the address without the token.
- `FLOWN6_LOCAL_TOKEN` (at least 32 characters `A-Z a-z 0-9 - _`) sets a fixed token for scripts
  and development (e2e tests, the Vite proxy, `tools/perfgen`). Programs started by FLOW never
  inherit it.

## Consequences

- A bookmark of the bare address stops working after a restart; the user opens the program again
  (or the printed address). The cookie lives as long as the browser session.
- Residual risk: cookies are sent to every port of `127.0.0.1`. If another local user runs a
  server on some port and the examiner's browser navigates to it from a page on `127.0.0.1`
  (same site), the `flow_t_*` cookies go along. A per-start host name (`<random>.localhost`)
  would close this but is not resolved by every browser and platform; left open.
- `GET /api/launcher/detect?image=` is gone: detection opens the whole image and therefore is
  `POST` only (JSON body `{ image, unlock }`).

## Addendum 2026-12-25: the token stays out of the browser's command line

The browser was started with `/?t=<token>`. Command lines of running processes are readable by
other users on many systems (`ps`, `/proc/<pid>/cmdline`), which is exactly the audience this
token keeps out.

- A browser that FLOW opens itself gets `/?once=<code>`: a random code that is valid for one
  request. It is answered like `t` (cookie, `303` to the address without it) and is used up
  afterwards; a second request with the same code gets `401`.
- A program that starts another one (FLOW → FLOW Explore) fetches such a code from it with
  `POST /api/launcher/one-time-code`, authorised by the token it read from stdout.
- The printed address and `--json` still carry the token: they go to the terminal or the pipe of
  the person who started the program, not into an argument list.
