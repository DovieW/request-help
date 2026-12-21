# Windows pilot acceptance

Keep production closed until the live checks pass. Use a disposable Windows
Pro x64 account with a willing person at the keyboard, a test folder and
nothing private open. Use Kubuntu on the owner tailnet with the private inbox
and viewer. Do not send a real family invitation for an unattended test.

Record UTC time, client version, test network, result, request ID where
applicable, and the observed stop time. Keep notes, device credentials,
invitation codes, tokens, personalized executables and viewer URLs out of reports.

## Before inviting someone

- [ ] Check the private inbox and viewer from Kubuntu. Use the operator
  credentials on each private origin. A feed-only token must never open
  either site.
- [ ] Confirm the existing Cloudflare Access policies still protect the
  original MeshCentral instance. Review the tunnel allowlist, default 404
  and tailnet grants. Verify the effective Cloudflare zone rate limits on
  invitation download, claim and enrollment before rollout. Leave normal
  polling, agent and relay connections usable. The application also throttles
  invitation and setup attempts.
- [ ] Confirm internal TLS expiry, public leaf, agent ServerID, certificate
  readability inside MeshCentral and a recent successful agent handshake.
  Check application and maintenance health, backup verification and a cold
  restore using a disconnected copy.
- [ ] Check that the Windows release and agent match their recorded checksums.
  The app is unsigned and personalized per invitation. Windows reputation
  checks may warn or block it. If blocked, stop, collect the exact message
  and review it together. Leave SmartScreen, antivirus and TLS checks on.

## At the Windows desktop

| Exercise | Expected outcome |
| --- | --- |
| Read the address and code from a phone | Type the address ending in `/invite` on Windows. Correct a typo and submit with Enter. Lowercase and omitted dashes work. No sign-in is needed. A second download with this code fails. |
| Open the full link for the same invitation | Download without entering a code. Both copies open the native consent window first. Closing creates no enrollment, viewer, installed service or login entry. |
| Cancel or expire an unused invitation | Both new downloads and the earlier downloaded copy refuse to start help. |
| Start one-time help | The other copy can no longer start help. The code and link both stop working. The inbox shows the agent becoming ready. Opening the viewer asks for local consent. |
| Decline the screen prompt | No desktop content or input reaches the operator. Disconnect the pending viewer or wait two minutes for cleanup. |
| Approve the screen prompt | Confirm Dovie's name, the visible indicator, screen rendering, mouse and keyboard using a harmless test window. |
| Request Files during screen control | Desktop control pauses. Declining or ignoring the request grants no Files access. Repeat under explicit timed access. |
| Approve Files | Confirm the separate Files prompt. Browse the test folder, upload, download and delete a test copy. End file access and confirm the view stops. Check that the old viewer cannot reconnect. |
| End or close the attended app | The agent and any children stop, viewer disconnects, the approval disappears and no new session can start without consent. |
| Revoke from the inbox | Active desktop and Files access stop. Verify the client notices, and that no stale share can be reopened. |
| Drop the network and test expiry | Confirm local stop stays responsive without the network. The supervisor checks remote state every four seconds, with a 17-second contact deadline. Record actual stop times and verify cleanup after reconnect. |
| Opt in to repeat help | Install with the desktop idle. Check shortcuts, credential storage and the notification helper after sign-in. There must be no active agent when idle. |
| Test both request directions | Verify notification, acceptance, decline, cancellation, expiry and fresh consent. Repeat a session after group rotation and after a reboot. |
| Enable a short timed window | Reconnect without another desktop approval during that window. Confirm Files still prompts. End early, then separately verify natural expiration. |
| Upgrade and uninstall | Test with Diagnostics open. Check retry messages and helper restart. Uninstall, verify local removal, revoked pairing and no auto-start residue. |
| Check Windows-specific limits | Confirm behavior with display scaling, lock screen, sleep, reboot and a normal UAC prompt. Do not assume an unelevated session can interact with a protected desktop. |

## Filtered networks

Repeat the connection checks on an ordinary external network and separately
on a network managed by the target filter. An HTTPS download can succeed
even when MeshAgent rejects the certificate presented on its WebSocket.
Compare the operator's verified edge hash with the pilot log. If a filter
reissues TLS, arrange a provider-approved configuration for the support host
and verify both certificate and identity checks again. Never adopt an
unverified certificate from a failed connection. Leave the filter and
Cloudflare Access enabled. Treat untested networks as unverified.

## Rollback

1. Stop issuing links and revoke active grants. Check that revocations have
   drained and agents have stopped.
2. Restore the previous pilot ingress allowlist from its private snapshot.
   Preserve all unrelated tunnel entries and the original Access applications.
3. Stop the pilot writers. Restore the reviewed application release and
   container images. Restore the database only if necessary and only from a
   verified SQLite backup. Reconcile all active or recently revoked grants
   before admitting clients.
4. If reverting MeshCentral, restore its matching data volumes and configuration
   offline. Preserve the agent identity. Verify the private CA and current
   public certificate before reopening private routes.
5. Confirm both private origins, a synthetic claim, revocation and cleanup.
   Keep production and the existing MeshCentral deployment independent.
