# Service deployment

Use a dedicated pilot. Keep the existing MeshCentral deployment and its
Cloudflare Access applications unchanged. A native agent cannot complete an
interactive browser sign-in. Only the narrow public endpoints below belong
on the separate agent hostname. Use two authenticated private origins for
the owner inbox and viewer, reachable only over the operator's tailnet.

## Network and trust

| Route | Destination | Access |
| --- | --- | --- |
| `/invite`, `/static/inbox.css`, `/static/invite.js` | Loopback 13100 | Public invitation shell |
| `/api/invite/download` | Loopback 13100 | JSON POST with either a one-time code or a full invitation ticket |
| `/api/device/` operations | Loopback 13100 | One-time claim or setup, then a device bearer token |
| `/agent.ashx`, `/meshrelay.ashx` | Loopback 13105 | MeshCentral agent and relay WebSockets |
| Inbox, forms and event feed | Loopback 13101 | Private HTTPS with owner Basic auth or the feed-only token |
| Viewer and its WebSockets | Private HTTPS proxy to loopback 13104 | Operator-only route and Basic auth |
| `/control.ashx` | Internal MeshCentral WSS | Dedicated bridge and provisioning accounts |

Use [the Caddy example](Caddyfile.example) or put the equivalent path
allowlist directly into the tunnel. Preserve the Host header. Default other
public paths to 404. Keep the viewer, inbox, health, control and account pages
off the public hostname. The public Flask process has no MeshCentral
credentials and mounts releases and agent files read-only. Both Flask
surfaces share the SQLite database, so isolate and maintain the entire host.

Keep request bodies and invitation responses out of access logs and caches.
For code downloads the service allows five attempts per IP and 60 total per
minute per process. Full links, claims and enrollment share a separate limit
of 20 per IP and 240 total. These counters reset on restart. Verify the edge
rate limits before rollout. The tunnel must supply a trusted `CF-Connecting-IP`
and prevent direct access to the origin.

1. Pull the reviewed image pinned in [the MeshCentral Compose file](compose.mesh-staging.yaml).
   It uses `pull_policy: never` to avoid an unreviewed image change. Populate
   `private/mesh-staging/config.json` from the [configuration example](meshcentral.example.json).
   Set the public alias to the agent hostname and allowed origin to the
   private viewer hostname. Bind all published ports to loopback. Expose the
   local HTTP agent listener only to the trusted local tunnel or proxy.
   Disable WebRTC and unsolicited agent updates. Keep the data directory and
   its agent signing identity through every upgrade.
2. Use a trusted internal web certificate valid for the private broker and
   viewer proxy's upstream names. Set `WEBSOCKET_CLIENT_CA_BUNDLE` on the
   private and maintenance services for a dedicated private CA. Mount that
   CA in the viewer proxy too. Never disable certificate verification. The
   public agent also needs the correct independently verified MeshCentral
   ServerID in its MSH file.
3. With Cloudflare TLS termination, set MeshCentral's `certUrl` to the
   verified **public leaf certificate** file. Seed it using a validated TLS
   connection with SNI and public roots before starting MeshCentral. Mount
   only `private/mesh-staging/edge` into maintenance at `/edge` and set
   `EDGE_CERT_DIR=/edge`. Give UID 10001 write access to that directory
   and MeshCentral traversal and read access to that public certificate.
   Maintenance verifies the leaf every three minutes and atomically replaces
   changed content. Verify MeshCentral loaded the expected hash after a
   rotation. Monitor agent connection failures and certificate expiry.
4. Use a non-admin broker with only remote control and guest sharing on
   dedicated groups. Deny terminal, AMT, registry and software access. Use a
   separate normal user for provisioning groups, without site administration.
   It grants the broker rights only on new groups. Existing manual groups are
   unaffected. Keep administrative recovery credentials outside runtime
   secrets. Never log into the viewer as an administrator for routine support.

## Files and release staging

Run Compose from this directory. Keep `.env` and `private/` out of Git.
The application runs as UID 10001. Give it access to `private/state`,
`private/agents`, `private/release` and `private/secrets`. Use mode 0700 for
private directories and 0600 for secret files. Provide these environment
values with your own hostnames and usernames.

```dotenv
PUBLIC_ORIGIN=https://support-agent.example.test
PRIVATE_ORIGIN=https://support-inbox.example.test
MESH_CONTROL_URL=wss://mesh/control.ashx
MESH_VIEWER_ORIGIN=https://support-viewer.example.test
MESH_USER=support-bridge
PROVISION_USER=support-provisioner
```

Use a local Compose override to attach the private and maintenance containers
to the broker network. If the control connection goes through the private
Basic auth proxy, set `MESH_BASIC=1` and use the same owner password there.
The direct internal WSS route uses MeshCentral credentials alone.

In `private/secrets`, store separate random secrets of at least 32 characters
in `owner_password`, `session_key`, `feed_token`, `mesh_password` and
`provision_password`. Put the 96 hexadecimal characters of the verified
MeshCentral agent ServerID in `mesh_server_id`. Do not use the TLS leaf hash
as the ServerID.

[Build the family packages](../desktop/README.md), verify the official agent
against the reviewed distribution and stage the files into a fresh directory.
From the repository root, with the same build variables set, run the command
below. The output directory must be readable by the service UID.

```sh
python3 tools/stage_release.py deploy/private/release-next \
  --origin "$REQUEST_HELP_ORIGIN" \
  --client dist/windows/request-help.exe \
  --installer dist/windows/Request-Help-Windows-x64.exe \
  --agent /path/to/reviewed/MeshService64.exe \
  --agent-sha256 "$REQUEST_HELP_AGENT_SHA256"
```

While idle, back up the old release, switch the staged folder to
`private/release` and recreate all application containers so the bind mounts
resolve to the new directory. Run `docker compose config --quiet`, then
`docker compose up -d --build --wait`. Check each health status, sign into
the private inbox as `owner` and verify a synthetic invitation before rollout.

For the original profile mode, create one dedicated MeshCentral group per
computer. Use **Advanced setup profile** in the inbox and stage the matching
official executable and private MSH file under its device ID with
`tools/stage_agent.py`. Windows foreground mode requires `--argument connect`.
The setup file expires after 24 hours or one successful enrollment. Legacy
profiles have no Files feature.

## Kubuntu operator alerts

Install `notify-send` and `xdg-open`. Keep a directory named
`~/.config/request-help-owner` at mode 0700. Store the private HTTPS inbox
origin without a trailing slash in `origin` and a local 0600 copy of the
feed-only secret in `feed_token`. The notifier does not need the owner
password. From the repository root, the following commands mark existing
events as seen and install the optional per-user listener.

```sh
python3 tools/notify_owner.py --baseline
install -Dm700 tools/notify_owner.py ~/.local/lib/request-help/notify_owner.py
install -Dm644 desktop/packaging/request-help-inbox.service ~/.config/systemd/user/request-help-inbox.service
systemctl --user daemon-reload
systemctl --user enable --now request-help-inbox.service
```

To stop alerts, run `systemctl --user disable --now request-help-inbox.service`.
See [acceptance and rollback](../docs/acceptance.md) before moving beyond the pilot.
