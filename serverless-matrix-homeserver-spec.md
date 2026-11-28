# Private family Matrix homeserver — release contract

This specification replaces the general-purpose federating homeserver plan. It defines acceptance, not a claim that the current revision passes. The former plan is available in git at `1255bcc:serverless-matrix-homeserver-spec.md`.

## Deployment and scope

One administrator manages local accounts for a family of roughly ten active users (capacity target, not an admission limit). No public signup, guests, remote joins, public directory, bridges, calls, or server-side plaintext search. Account suspension, device revocation, password reset, backup and restore must not require editing DynamoDB rows by hand. Password reset does not recover encryption keys.

Target unmodified Element Web and Element X Android for private encrypted DMs and groups. Record client builds and any discovery configuration needed. Do not imply iOS push or other client support without testing. Support classic sync and the native simplified sliding sync profile used by those clients. Matrix v1.19 client-server semantics apply to supported operations; document intentional restrictions, and advertise only verified versions and capabilities. Never simulate success for an unsupported write.

Media download requires a valid local session and an opaque MXC ID. A local account that obtains an MXC ID outside the room can fetch the ciphertext, but the attachment key is only shared in the encrypted room event. MXC access is not a room ACL; do not treat MXC IDs as public links.

Federation is disabled inbound and outbound. New family rooms must be explicitly non-federatable. A later deployment may support new federatable rooms; conversion of existing rooms is not promised. Preserve stable server name and identifiers across upgrades and restores. The family module uses one permanent hostname for both Matrix IDs and HTTPS; supply an existing us-east-1 ACM certificate and optionally a public Route 53 zone ID for its CloudFront A alias. The zone and certificate remain externally owned. No federation DNS is needed now. Set `advertise_simplified_sliding_sync = true` on the family module to advertise the unstable native profile required by the tested Element X build; this does not change the stable version list or HTTPS discovery URL.

Non-federatable is a room property, not an account property. A future implementation may allow existing local IDs to join remote rooms, subject to their admission rules, without converting local-only rooms. Federation discovery can delegate the endpoint without changing IDs. This requires signing and validating federation traffic and supporting remote room versions, device keys and encrypted to-device traffic; it is not a configuration toggle. Moving to a different implementation still requires account/device/backup migration. Remote servers retain membership metadata and ciphertext and can generate traffic while the family is offline.

## Runtime and persistence

Keep the existing Rust native HTTP runtime, Lambda workers, on-demand DynamoDB, private S3 media, CloudFront and OpenTofu. No always-on instance, provisioned concurrency or NAT gateway. Commit durable state before acknowledging a mutation. Scope transaction IDs to the protocol-defined caller and operation. Use Streams and AppSync notifications as wakeups, never as the source of sync history. SQS workers tolerate duplicate records and partial failures. Do not promise exactly-once external notification delivery across worker crashes.

Ten users does not mean ten devices, ten events, or a bounded lifetime history. A private room currently permits ten distinct local member records, including invited or departed accounts. To-device delivery permits up to 32 recipients per transaction across up to ten users, with a separate byte limit. Specify and enforce resource limits, paginate without silent truncation, and exercise limits with realistic encrypted payloads. Never log tokens, passwords, recovery keys, media bodies or push keys. The default push deployment exposes its dead-letter queue without creating billable alarms. `enable_push_alarms = true` adds optional CloudWatch alarms and a custom gateway-failure metric; review their recurring charges separately from the baseline deployment.

## Release gates

| Gate | Minimum observable acceptance |
|---|---|
| Admission and authorization | Closed signup; revoked sessions rejected; an outsider cannot discover private membership, history or attachments through alternate APIs. |
| Conversation | Create DM and group, invite, accept, send, retry, edit, react, reply in thread, redact and paginate encrypted history on the target clients. Verify access before joining, after leaving and after rejoining. |
| Sync durability | Resume both sync modes after disconnect, cold start, missed wakeup and concurrent send. No lost committed events, device-list changes or to-device key shares. Limited timelines have a usable backfill path. |
| Devices and recovery | Two devices per user; verify trust, exchange keys, revoke a device, restore keys on a fresh device with recovery material, decrypt an old attachment. No server escrow. |
| Notifications | Background/locked Android receives an eligible encrypted notification; tap opens correct room. Muted/read events suppressed. Retry for one device does not starve another. |
| Administration | Rehearse upgrade, rollback and isolated restore of accounts, event history, media and secrets. Verify old clients resume safely or receive explicit resync errors; revoked credentials do not silently regain access. |
| Cost | Review the production OpenTofu resource graph: no long-lived provisioned compute or other resources billed per minute/hour merely for existing. Request-driven Lambda and CloudFront are permitted, as are durable storage charges. A temporary ARM compilation host belongs only to development. Measured idle billing is not a release gate. Run `tofu show -json <saved-family-plan> | node scripts/check-family-cost-plan.mjs` as a baseline check. Review external resources and pricing separately; use `--allow-push-alarms` only when explicitly accepting monitoring charges. |

For code-only rollback, retain a tested previous native ZIP using `rollback_archive`. Retain the archive and its Lambda Web revision in a separate apply before setting `use_rollback = true`. Review the saved switch plan with `tofu show -json <saved-plan> | node scripts/check-family-rollback-plan.mjs <previous-zip-sha256>`. A passing plan only switches traffic to the retained revision; it does not rebuild either revision. This does not restore data, revert push workers, or make an older binary compatible with newer data. Verify compatibility and client resume before considering rollback safe.

Track protocol obligations and upstream test mappings in `tests/conformance/inventory.json`; use `tests/platform/` for client/deployment evidence. For each gate record revision, environment, client versions where applicable, commands, result and untested boundaries. Fixture-only, staging and real-device results are distinct. A passing endpoint smoke test does not certify the whole gate. Prioritize authorization and recovery failures over new features. Release only with reproducible evidence for every gate and explicit administrator acceptance of documented limitations.
