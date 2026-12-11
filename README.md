# Request help from Dovie

A private remote-support workflow using native desktop controls and the official
MeshCentral agent. Opening or submitting a request connects no agent. The inbox
is for the operator and the public service handles only enrolled devices.

## Run the service locally

Use Python 3.13 or later in a virtual environment and install `requirements.txt`.
`python -m unittest discover -s tests -v` runs the local service checks with a
fake MeshCentral server. They do not exercise a real agent or relay.

`deploy/compose.yaml` runs three containers. The device API and owner inbox
listen on separate NAS loopback ports. The maintenance container retries
remote revocation and prunes old request text and notification events. The
request database is shared by the three containers. Back it up using SQLite's
backup facility. Never copy an open SQLite database as a raw file.

## Stage the network

Review `deploy/Caddyfile.example` and `deploy/meshcentral.example.json` before
applying any live changes. Test an isolated support-only MeshCentral instance.
Configure its main HTTP listener and its HTTP agent-only listener to be
reachable by the local proxies only. Set `TLSOffload` to the actual trusted
proxy address on the new instance. Preserve the existing instance and the
existing device enrollment. Avoid an always-on administrator session in this
support instance. Create a separate MeshCentral bridge account with desktop and
guest-share rights for the support groups only. Store its control login secret
locally. Where possible use a dedicated MeshCentral login token for that account.

1. Create `deploy/private/{state,agents,secrets}` owned by container UID 10001.
   Store random secrets in files named `owner_password`, `session_key`,
   `feed_token`, and, when the relay is staged, `mesh_password`. Limit access
   to the owner and the service UID. Set the local Compose environment values.
   The control URL must be the verified private `wss://.../control.ashx` route
   and the viewer origin its matching private HTTPS origin. Use a trusted local
   route to that reverse proxy from the service containers. Set the viewer Basic
   auth password to the same value as the private inbox's `owner_password`.
2. Map a new support-agent hostname in the **existing** Cloudflare Tunnel to the
   dedicated HTTP ingress listener. Match only the two agent WebSocket paths and
   device API routes in the example. Never map the support viewer or inbox to
   that public hostname. Rate-limit new enrollment attempts at the edge.
3. Publish the inbox and authenticated support viewer only on the owner
   tailnet route. Restrict the private routes with tailnet grants and enable
   Basic auth for the viewer. The public agent must validate the edge
   certificate and MeshCentral identity on 443. Test the actual handshakes and
   relay hostnames. Disable direct WebRTC.
4. To roll back, remove the new public hostname and private routes, revoke
   active support shares and stop the isolated instance. Leave the existing
   MeshCentral deployment and Cloudflare rules in place.

## Set up a device

Create one isolated MeshCentral group for each computer. Sign in to the inbox
as `owner` and generate a setup profile for that group. It expires after
24 hours or first use. The profile contains a device ID used to locate its
agent artifacts. Before sharing it privately, stage official MeshCentral
binaries and the corresponding private MSH file using `tools/stage_agent.py`.
Never commit or publicly release profiles, group IDs, enrolled binaries, or
MSH files. Check that the exact official binary can run in the foreground
without installing a system service and can show consent in the user's
desktop environment. Stage artifacts only for verified combinations.

Import the profile in the native window. Credentials are stored in the OS
credential store. To receive incoming requests while the main window is
closed, configure the per-user login helper described in
[desktop/README.md](desktop/README.md). The app starts the agent only after
the user chooses attended help or enables a timed window. Remote control
uses a desktop-only MeshCentral share. The installed version must be tested
for denial, expiry, and active disconnection on revocation before use.

## Browser Mods integration

From a client on the tailnet, poll `GET /api/notifications?after=0` with
`Authorization: Bearer <feed credential>`. Use the private inbox origin.
Persist `next_cursor` after handling the events and poll again for batches of
100. The credential cannot open the inbox or act for a device.

```json
{"events":[{"id":42,"type":"support.requested","inbox_path":"/inbox"}],"next_cursor":42}
```

Show “A support request arrived” and link to the private inbox. Events don't
contain request notes, device names, enrollment material, or remote-control
links.

`deploy/compose.mesh-staging.yaml` is a loopback-only starting point for
checking the isolated MeshCentral listener. Populate
`deploy/private/mesh-staging/config.json` with a local copy of the example
before starting it. Keep the staging instance disconnected from public DNS.
Review the MeshCentral version and certificate handling before promotion.
