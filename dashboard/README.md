# Dashboard

The web dashboard of TravelPi: a progressive web app built with SvelteKit and TypeScript,
rendered on the server (Node.js adapter). It runs without system privileges and talks to
`travelpid` only through the API described in [`api/`](../api/). The browser never talks to
`travelpid` directly.

## Run it on a laptop

Start `travelpid` in simulation mode in one terminal:

```sh
cd daemon
cargo run -- --simulate
```

Start the dashboard in a second terminal:

```sh
cd dashboard
npm install
TRAVELPID_SOCKET=../daemon/travelpid.sock npm run dev
```

Open <http://localhost:5173>. The values change by themselves, without reloading the page.

`TRAVELPID_SOCKET` is the socket of `travelpid`; without it the dashboard uses
`/run/travelpid/api.sock`, the path on the device.

## How the status gets to the browser

1. The page is rendered on the server with the current state from `GET /v0/status`
   (`src/routes/+page.server.ts`), so it is complete before any script runs.
2. In the browser, an `EventSource` opens `/api/events` (`src/routes/api/events/+server.ts`).
   That route opens `GET /v0/events` of `travelpid` and passes the events on unchanged. Each
   event replaces one section (`ap` or `uplink`) on the page.
3. If `travelpid` cannot be reached, the route sends one `travelpid_unavailable` event and ends;
   the browser opens the stream again after 5 seconds (`retry`).

## How a command gets to travelpid

The browser sends `POST /api/<section>/<command>`, for example `/api/uplink/connect`, with the
same body as in `api/openapi.yaml` and always with `content-type: application/json`. The route
(`src/routes/api/[section]/[command]/+server.ts`) passes it on and returns the answer unchanged:
`202` when the command is accepted, otherwise an error with `code` and `message`. The result of
the command then arrives over the event stream.

Only the commands listed in `src/lib/server/commands.ts` are passed on. The content type is
required so that another website open in the same browser cannot give commands.

The client for the socket is `src/lib/server/travelpid.ts` (only `node:http`, no extra
packages). The types of the sections are in `src/lib/status.ts` and follow `api/openapi.yaml`.

## Checks

```sh
npm run check   # types (svelte-check)
npm run lint    # Prettier and ESLint
npm test        # Vitest; the client is tested against a fake travelpid on a Unix socket
```

## Run it on the Pi

```sh
npm run build
```

The dashboard has no runtime dependencies, so the `build/` folder is all the Pi needs. Copy it
there and start it with Node.js:

```sh
TRAVELPID_SOCKET=/path/to/api.sock PORT=3000 node build
```

Tested on a Raspberry Pi 3 Model B with Node.js 24 LTS and `travelpid --simulate`: the page
loads from another device in the network, the values update live, and when `travelpid` is
stopped and started again the page shows a warning and then goes live again without reloading.
The dashboard process uses about 70 MB of memory.

Also tested on the Pi with the real modules `ap` and `uplink` (not yet on `main`): both cards show
the real state of the own Wi-Fi and the upstream Wi-Fi and update live, for example when the
upstream connection is taken down or the USB Wi-Fi adapter is unplugged.

## Not done yet

- There is no login yet (TRA-48). Until then every device in the own Wi-Fi can see the status
  and give commands.
- No page uses the commands yet (TRA-37).
- No HTTPS (TRA-47) and no installable PWA (TRA-50) yet.
