# Serverless Matrix homeserver — implementation specification

**Revision:** 1.0 · 2026-11-24  
**Audience:** Implementation agent / engineering team  
**Status:** Approved architectural direction; implementation and deployment feasibility tests outstanding.  
**Protocol baseline:** Matrix v1.19, plus native Simplified Sliding Sync (MSC4186).  
**Implementation:** Rust, loaded as a Node-API native addon inside AWS Lambda Web Functions; native Rust Lambda Event Functions for asynchronous workers.  
**Infrastructure as code:** OpenTofu.

## 1. Mission and mandatory decisions

Build a low-idle-cost, serverless Matrix homeserver for private messaging and standards-based federation. Existing Matrix clients must connect without custom patches, AWS credentials, or a proprietary transport. Prioritize **low continuously consumed memory first, low active CPU second**. Correctness, security and interoperability are non-negotiable.

The defining pattern is an HTTP server that handles many concurrent Matrix `/sync` long polls in one Lambda Web Function execution environment. Waiting requests suspend as Rust async futures. A durable DynamoDB commit triggers a DynamoDB Streams Event Function, which publishes an AppSync Events notification to all live web environments. Each environment independently wakes the relevant pending requests and reads committed state from DynamoDB. No application-side polling loop is used to discover database changes.

### 1.1 Locked architectural decisions

- Implement all homeserver logic in Rust. Use `napi-rs` to expose an in-process native addon (`.node`) to the supported managed Node.js 26 Web Function runtime. The JavaScript entrypoint is only a lifecycle/bootstrap shim. Rust owns the HTTP listener, routing, Matrix logic, AWS clients, background subscription, and all request bodies. No Node.js HTTP reverse proxy, child Rust process, second server, WebAssembly, or parallel TypeScript implementation.
- Use Tokio and Axum/Hyper; use Ruma for Matrix types, signing, canonical JSON, event authorization and state resolution wherever verified against the target room version.
- Use Rust `lambda_runtime` binaries on ARM64 Amazon Linux 2023 (`provided.al2023`) for conventional Event Functions. Reuse the same protocol and storage crates.
- Use DynamoDB on-demand as the authoritative protocol store; S3 for attachments and large immutable state objects; DynamoDB Streams for committed outbox detection; AppSync Events as a non-durable broadcast wake-up channel; SQS for durable work triggers; EventBridge Scheduler for low-frequency recovery and explicit expiry/retry timers.
- Provision and manage cloud infrastructure through OpenTofu, including Web Function resources, revisions, endpoints, routing, policies, and dependencies. No manually maintained production resources.
- Use a single AWS region, no VPC/NAT gateway, no EC2, no long-lived container, no RDS, no Redis, no always-on queue consumer, and no provisioned concurrency. The system must be able to scale to zero when there is no incoming traffic.
- Preserve Matrix HTTP long polling rather than moving clients onto AppSync directly. AppSync is private implementation infrastructure, never a client-facing messaging protocol.
- Treat all process memory, local disk, AppSync delivery and SQS delivery as non-authoritative. Persist before acknowledging or notifying.

### 1.2 Functional scope

| Required for production acceptance | Out of scope |
|---|---|
| Standard Matrix client-server APIs; Element Web/Desktop and Element X iOS/Android | Voice/video calls, TURN, MatrixRTC, WebRTC relays |
| Classic `/sync` and native Simplified Sliding Sync | Proprietary client or sync proxy |
| Direct and group conversations, rooms, spaces, invitations, membership and history | Bridges/application services, external identity service |
| Text, encrypted images/documents/files, edits, replies, reactions, redactions, threads | Server-side plaintext search of encrypted content |
| E2EE by default in locally created conversation rooms; multiple devices, verification, key backup, recovery | Server-side decryption, key escrow, server-generated client private keys |
| Federation with existing Matrix homeservers including Synapse, encrypted messaging, remote joins and media | Unlimited public-room workloads or guaranteed compatibility with obsolete unsupported room versions |
| Read receipts, typing, room/account data, push notifications | Guaranteed prevention of client-side calls inside opaque encrypted events |

Start with administrator-provisioned accounts or controlled registration tokens, not open registration. Use legacy password login with UIA and refresh tokens. OAuth 2.0 is not a baseline requirement if the chosen clients demonstrably support legacy login. Test this before claiming Element X compatibility; do not implement fake OAuth endpoints. Remote unencrypted rooms may be joined by default for interoperability. Encryption cannot be retroactively imposed on remote rooms, nor can the server guarantee that a user trusts every recipient device.

### 1.3 Compatibility contract

Use the official Matrix v1.19 Client-Server API, Server-Server API, room-version specifications and appendices as normative sources [M1–M4]. MSC4186 is an explicit additional compatibility requirement [M5]. Generate a checked-in endpoint/requirement matrix from upstream machine-readable API definitions, marking each mandatory behavior, optional feature, supported legacy route and conformance test. Endpoint lists in this document are implementation inventories, not exhaustive replacements for those definitions.

Target room versions 6–12, with 12 as the default for new rooms. Implement and test each before advertising it. Ruma's state-resolution crate explicitly does not guarantee versions 1–5 and lacks state resolution v1 [R1]. Do not advertise these versions or silently apply a newer room's rules; reject unsupported rooms with the specified error. Supporting versions 1–5 would require additional, independently tested legacy algorithms and is outside this production baseline. This is an explicit compatibility boundary, not a restriction on federation with modern servers.

## 2. System topology

```mermaid
flowchart TD
    C[Standard Matrix clients] --> CF[CloudFront: HTTPS and OAC]
    F[Remote Matrix homeservers] <--> CF
    CF --> W[Lambda Web Function: Rust addon inside Node.js]
    W --> D[(DynamoDB: durable state and outbox)]
    W <--> S[(S3: media and immutable blobs)]
    D --> DS[DynamoDB Streams]
    DS --> O[Rust Event Function: outbox dispatcher]
    O --> A[AppSync Events: /matrix/changes]
    A -. WebSocket broadcast to every live web environment .-> W
    O --> Q[SQS work queues]
    Q --> E[Rust Event Functions: federation, push, repair]
    E <--> D
    E <--> F
    E --> P[Matrix push gateway]
    T[EventBridge Scheduler: recovery and due work] --> Q
```

| Resource | Responsibility |
|---|---|
| Web Function | Client-server API, media endpoints, inbound federation, signing-key API, long polling |
| DynamoDB | Users/sessions, room event graph and authorization state, sync log, device keys, to-device inboxes, durable outbox, federation retry state |
| AppSync Events | IAM-authenticated publish/subscribe notification only; one outbound WebSocket per live environment |
| Outbox dispatcher | Deliver hints, enqueue durable work and record dispatch progress |
| Federation sender/repair workers | Sign and transmit outbound transactions, recover missing graph data, retry failures |
| S3 | Private attachments, immutable large state manifests/blobs, versioned deployment artifacts (separate buckets) |
| CloudFront/ACM/DNS | Stable homeserver hostnames, TLS, origin protection, pass-through HTTP |
| Secrets Manager/KMS | Persistent server signing key and sync-token secrets, protection at rest |
| CloudWatch | Metrics, bounded logs, alarms and billing visibility |

An environment can be terminated, suspended, replaced or scaled independently of every other environment. Never require affinity between consecutive `/sync` calls or between federation transactions. Each Web Function environment uses the same persistent server identity and the same DynamoDB data.

## 3. Rust native Web Function runtime

### 3.1 Build and dependency choices

Pin stable Rust, Cargo.lock, Node.js 26, the Node-API ABI level, `napi`/`napi-derive` and all dependencies. Suggested crates: `tokio`, `axum`, `hyper`, `tower`, `serde`, `serde_json`, `ruma` with narrowly selected features, `ruma-signatures`, `ruma-state-res`, `aws-config`, `aws-sdk-dynamodb`, `aws-sdk-s3`, `aws-sdk-sqs`, `aws-sdk-secretsmanager`, `aws-sigv4`, `tokio-tungstenite`, `rustls`, `argon2`, `tracing`, and `lambda_runtime` for workers. Choose exact crate versions only after checking compatible Ruma and AWS SDK dependency trees. Ruma is a protocol library, not a turnkey homeserver; the agent owns correct graph ingestion and authorization orchestration.

Use Linux aarch64 native build artifacts compiled in a reproducible ARM64 environment compatible with the actual managed runtime's glibc/OpenSSL ABI; prefer rustls for outbound TLS. No x86 binaries. Compile the addon as a `cdylib` with Node-API exports and name the artifact `matrix_native.node`. Link only required features, strip release debug symbols into separate debug artifacts, and benchmark allocator behavior. Do not enable every Ruma/SDK feature or include a client E2EE SDK in the server.

### 3.2 Bootstrap contract (single runtime design)

Web Functions run managed HTTP-server runtimes, not event handlers. AWS supplies `AWS_LAMBDA_HTTP_ENDPOINT` (`host:port`); the listener must bind that address within 10 seconds of process startup [A1–A4]. AWS supports native Linux ARM64 dependencies, but a native addon owning the listener is **not explicitly guaranteed by the documentation**. Prove this on AWS before writing the full server (see §3.5).

Deployment archive root:

```text
index.js
matrix_native.node
```

The entrypoint requires the addon once and calls its exported `start(endpoint)` function. `start` starts one Rust-owned Tokio runtime, binds the provided socket, starts Axum, and returns an asynchronous handle/promise that reports fatal failure or completion. The native implementation must hold a referenced Node/libuv lifecycle handle while serving, or the bootstrap must explicitly keep the process alive until the native server stops. A pending JavaScript Promise alone is not sufficient to keep Node alive. Do not spin an event loop, periodically poll Rust, or move request data across N-API.

Illustrative bootstrap contract (implement and test the exact addon exports):

```js
'use strict';
const native = require('./matrix_native.node');
const endpoint = process.env.AWS_LAMBDA_HTTP_ENDPOINT || '127.0.0.1:3000';
// Rust owns an explicit referenced Node-API lifecycle handle until serve exits.
native.start(endpoint).then(
  () => { process.exitCode = 0; },
  (err) => { console.error('native server startup/serve failed', err.code || 'fatal'); process.exitCode = 1; }
);
```

Expose controlled shutdown to Rust through a minimal `stop()` export if necessary for local tests and graceful termination. Handle SIGTERM when delivered, but correctness must not depend on receiving it. Release the lifecycle reference on shutdown/failure. Enforce startup idempotence; calling `start` twice is an error. Prevent Rust panics from crossing FFI. The native runtime must not block the Node main thread while binding, serving or waiting for network calls. Keep readiness independent of slow network initialization: bind quickly; lazily initialize AWS clients, secrets and subscription through fallible single-flight initialization; return appropriate 503 for requests if prerequisites are unavailable. Liveness probes must not imply that dependency initialization succeeded.

All incoming HTTP requests, including long polls, go directly from AWS's managed ingress to the Rust socket. Node does not parse HTTP, JSON or media, and does not maintain per-request objects. Do not use Lambda Web Adapter, a Lambda function URL event conversion or an internal HTTP proxy.

### 3.3 Memory-first concurrency design

- Use one Tokio runtime per web environment, initially two worker threads (the environment has two vCPUs), and explicitly cap blocking work. Use bounded semaphores for Argon2, signature verification, state resolution, large federation fetches and media uploads. Tune against real measurements; do not create a thread per request.
- Reuse one set of AWS SDK clients, credential provider, TLS pools and bounded federation HTTP pools per environment. Avoid loading the whole Matrix event graph, global membership map or all users' device keys at startup.
- Wait on `/sync` using a small per-request future with cursor, deadline, session identity and watch receiver. Do not retain room state or large buffers across the await. Drop waiters and permits on cancellation.
- Use bounded, byte-budgeted LRU caches with conservative TTLs for immutable events, state snapshots and verified federation keys. Cache invalidation is necessary for mutable data; strong reads remain authoritative for access control and committed cursors. Set explicit cache byte and entry budgets; start at 8 MiB total application-cache budget and measure.
- Use borrowed/shared immutable JSON bytes where appropriate. Parse canonical event objects only when required; do not duplicate entire PDUs or media. Bound response assembly, state-resolution working sets, compression buffers and HTTP connection counts.
- Stream media and large federation responses with backpressure. Bound S3 multipart buffer count and bytes per upload; do not buffer entire files. Avoid holding locks across network I/O.
- Rate-limit expensive cryptography and graph traversal. Offload eligible heavy asynchronous jobs to Event Functions rather than leaving long-lived environments with large retained allocator arenas. Synchronous federation operations must still meet their protocol deadlines and correctness requirements.
- Node's V8 heap and runtime memory, Rust allocations, stacks, TLS and AWS SDK buffers all count toward consumed memory. Tune `NODE_OPTIONS` only after proving stable boot and memory headroom; a V8 heap cap does not cap native memory. No garbage collector in Rust does not mean a small overall RSS is guaranteed.

Initial goals (not measured guarantees): idle environment consumed memory <= 128 MiB as a stretch goal, <= 256 MiB practical target with five pending clients; p95 empty-sync CPU <= 5 ms; idle CPU negligible except socket maintenance. Record memory/CPU before and after every significant subsystem addition. Enforce a conservative peak guard well below the 2 GB platform limit; begin throttling/deferring expensive work before OOM.

### 3.4 Web configuration

| Parameter | Initial setting |
|---|---|
| Web runtime | `nodejs26.x` |
| Architecture | ARM64 (Web Functions are ARM64-only; not a selectable setting) |
| Endpoint | `HomeRegion`, `IamAuth` |
| Revision request timeout | 120 s |
| Maximum concurrent requests/environment | 64 initially; measure and tune |
| Maximum environments/endpoint | 3 initially; AWS allows a minimum cap of 2 |
| Endpoint rate cap | 100 requests/s initially, plus application-specific limits |
| Typical client sync timeout | 30 s, honoring caller's shorter timeout |
| Maximum server sync wait | 60 s |
| CloudFront origin read timeout | 90 s, request quota increase if needed |
| Storage/network | No egress connector/VPC; public AWS endpoints over TLS |

AWS documents a fixed 2 GB memory ceiling, two vCPUs, 10 s listener initialization limit and 3–900 s request timeout [A3,A4]. `maxConcurrencyPerEnvironment` is a ceiling, not a promise; AWS can dynamically reduce concurrency. Reserve application concurrency for writes/federation/keys rather than allowing all slots to become occupied by sync waits. Limit long polls per device and environment, rate-limit abusive clients, and return protocol-compatible errors under pressure. Multiple environments are normal and all must independently subscribe.

### 3.5 Gate G0 — deployable runtime proof (mandatory first milestone)

Build the actual ARM64 `.node` archive and deploy it through the OpenTofu path. Do not proceed to full implementation until all of these are demonstrated on real AWS:

1. Managed Node.js loads the addon, Rust binds `AWS_LAMBDA_HTTP_ENDPOINT` within the startup deadline, AWS routes HTTPS to the native listener, and process remains alive with no Node HTTP listener.
2. Five concurrent 30–60 s held requests do not consume five environments by design; concurrent ordinary requests succeed while they wait. Measure actual environment count, memory and CPU rather than assuming placement.
3. Rust opens an IAM-authenticated AppSync WebSocket, waits for subscribe acknowledgement, and wakes all waiting requests in at least two execution environments on a single publish. Verify long-poll timeouts and scale-down/termination/reconnect behavior.
4. CloudFront OAC preserves Matrix Bearer and `X-Matrix` authorization headers, method, exact escaped request target and JSON content. Unauthenticated direct origin access is denied. Test streaming request/response, multipart S3 upload and the advertised media-size limit end to end; do not assume Event Function payload quotas apply to Web Functions.
5. Demonstrate OpenTofu create/read/update/import/destroy (disposable resources), revision deployment, rollback and no unexpected plan drift. Verify actual provider/API support including `always-amz-auth` OAC, runtime and endpoint policies.
6. Measure idle and loaded resource usage with AWS metrics, `/proc`/allocator measurements where available, and billing data; quantify Node baseline, Rust incremental cost and worst observed memory. Verify egress TLS, IAM credentials and rotation.

If any required capability is unavailable in the selected AWS region/runtime or cannot be made to work with this native-module design, report it as a blocker. Do not silently switch to a different runtime or architecture. This document does not claim G0 has passed.

## 4. Persistence architecture

Use multiple logical DynamoDB tables with on-demand capacity. Store immutable protocol objects separately from mutable projections. Select compact primary/sort keys and keep items below DynamoDB's 400 KiB limit. Never store entire rooms, entire device inboxes or full unbounded membership maps in a single item. Query by partition; prohibit full-table scans on the request path. Pagination must follow `LastEvaluatedKey` until the required logical range is complete.

### 4.1 Logical schema

PK = partition key, SK = sort key. This is the initial logical schema; combine physically only if access patterns and isolation remain demonstrable. Use padded sequence encodings if strings are used for ordering, or DynamoDB numeric sort keys. Never use lossy floating point for sequence arithmetic.

| Logical table | PK | SK / notes |
|---|---|---|
| Users | user ID | profile, account status, password hash, security revision |
| Sessions | token hash | user/device, expiry, revocation, refresh family |
| Devices | user ID | device ID; public metadata and security epoch |
| UIASessions | UIA ID | auth state, operation binding, expiry |
| Rooms | room ID | room version, revision, state group, current extremity manifest |
| Events | event ID | original canonical signed PDU + status and immutable metadata |
| EventEdges | event ID | predecessor/auth event ID and edge kind; reverse-edge access as needed |
| RoomTimeline | room ID | local timeline position, event ID, graph metadata |
| RoomState | state group ID | encoded (event type, state key) -> event ID, snapshot/delta manifest |
| RoomExtremities | room ID | event ID or immutable extremity manifest |
| Membership | user ID | room ID; versioned membership/visibility projection |
| RoomMembers | room ID | user ID; membership state and server |
| RoomDestinations | room ID | server name; authoritative or versioned projection |
| SyncHead | stream ID | committed sequence |
| SyncLog | stream ID | sequence, change type, durable entity reference |
| UserSync / RoomSync | user ID / room ID | sequence; efficient immutable change indexes if required |
| AccountData | user ID | global/room scope + event type; versioned records |
| Filters | user ID | filter ID |
| DeviceKeys | user ID | device ID; signed public keys |
| OneTimeKeys | user ID + device ID | algorithm + key ID; counts and fallback metadata |
| CrossSigningKeys | user ID | key usage and signed public keys/signatures |
| KeyBackupVersions | user ID | backup version, algorithm, ETag, count |
| KeyBackups | user ID + backup version | room ID + session ID |
| ToDeviceInbox | user ID + device ID | delivery sequence, encrypted event |
| DeviceInboxHead | user ID + device ID | current delivery/acknowledged positions |
| DeviceListChanges | user ID | sequence and changes; federation remote stream state |
| Receipts | room ID | receipt type + user ID + thread ID |
| Typing | room ID | user ID; expiry and revision |
| Media | origin server + media ID | owner, status, object version, size, hash, content type |
| RoomAliases | room alias | room ID, visibility |
| Relations | room ID + parent event ID | child event ID; relation type, timeline order |
| ClientTransactions | user + device/token scope | endpoint scope + transaction ID; result |
| FederationTransactions | origin server | transaction ID; progress, digest, final result |
| FederationKeys | server name | key ID; signed response, validity, trust metadata |
| FederationOutbox | destination server | delivery sequence; pending work and transaction references |
| Outbox | stable shard | unique work ID; immutable payload + dispatch state |
| RetryDue | time bucket + shard | due time + work ID; durable retry index |
| Pushers | user ID | pusher ID; gateway and configuration |
| SlidingSyncSessions | user + device | connection ID; versioned durable cursor/window state |

Maintain immutable, ordered projection histories or immutable manifest pointers when needed to build a sync response as of a captured watermark. A mutable `RoomMembers` row showing today's state is not sufficient to reconstruct yesterday's visibility or build a consistent historical sync. Event IDs and room IDs must be opaque, validated Matrix identifiers; do not parse a server suffix from room v12 room IDs. Use versioned schemas and escaping for composite keys.

### 4.2 Event storage and state

Store the original canonical signed PDU bytes, room version, event ID, room ID, type/sender/state key, depth, predecessor and authorization references, server timestamp, state-before/state-after group references, local stream position (if client-visible), and processing status (`accepted`, `outlier`, `rejected`, `soft_failed`). Keep local unsigned metadata separate. Redaction must expose the correctly redacted event and support removing disallowed content from durable storage in accordance with the room version and retention policy; do not treat original unredacted bytes as forever unpurgeable. Preserve protocol-required graph/auth information.

State groups are immutable maps `(event_type, state_key) -> event_id`. Use deltas against previous groups, bounded-depth compaction and materialized snapshots. Chunk large snapshots in S3 with immutable content-addressed or versioned objects, hash-verified manifests and DynamoDB pointers. Write and verify blobs before committing their visibility. Orphan cleanup is safe only after checking published references and grace periods.

Use a separate optimistic `room_revision` for concurrent room mutations. A local send that loses a CAS retry reloads current state/extremities and rebuilds its not-yet-committed event. A received remote PDU cannot be rebuilt; process its original signed graph references and resolve conflicts using the room-version algorithm. Avoid process-local locks as distributed correctness mechanisms.

### 4.3 Atomic commits and sync sequencing

For the initial private workload use one global committed sync stream. It is deliberately simple and may become a write bottleneck at high rates. Separate delivery positions for to-device inboxes and optional streams must remain independently correct.

For a local message or client-visible state mutation:

1. Authenticate and validate operation/transaction ID. Read authoritative state, room revision and global sequence head consistently.
2. Prepare the new event, new state/projection references, and durable work. Allocate the next sequence only as part of the eventual atomic commit (or contiguous block for a batch).
3. Execute `TransactWriteItems` with a conditional old head -> new head update, conditional room revision update, event/state pointers, ordered sync record(s), client transaction result, and an explicit notification outbox item. Persist durable federation fan-out intent if necessary. Include per-inbox heads and dedup records where applicable.
4. On conditional conflict reload/revalidate, bounded retry with jitter. If outcome is ambiguous, look up the durable transaction record before retry. Return success/event ID only after durable commit.

DynamoDB transactions are limited to 100 distinct item actions and 4 MiB aggregate [A9]. For larger operations, stage immutable objects, verify their completeness, then publish a small atomic manifest plus durable fan-out/reconciliation work. Do not expose partial room creation/join or acknowledge a cursor whose dependent projections are not queryable. For asynchronous projection building, commit a separate projection watermark atomically only when all relevant entries are ready; readers must respect that watermark.

Never allocate a global sequence with one write and insert its event later: clients could permanently skip a late record. Never rely on a GSI's eventual consistency for security-sensitive or cursor-critical reads. Use strongly consistent base-table reads; treat GSI results as discovery hints that require revalidation. Capture an upper committed watermark H for a response; return only changes at or before H, including membership/device/account data at that snapshot. Advance only across data that was delivered or safely represented by the protocol's pagination/gap semantics.

For small usage, querying the global log from `since` to H is acceptable when bounded. Do not repeatedly scan unrelated historical data. Add user/room change indexes as committed projections when the workload requires them. If a response is capped before H, use per-stream continuation positions, not H blindly.

## 5. Change notification and long polling

### 5.1 Outbox and dispatcher

Every client-visible durable change (room event, membership, keys, to-device message, account data, receipt, expiry, session revocation, etc.) must produce a notification outbox entry in the same transaction as its committed sync state. Do not directly broadcast arbitrary DynamoDB row mutations. Use `NEW_IMAGE` Streams on the Outbox table, filtering new notification/work records only; status updates must not recursively trigger publication.

Internal notification payload (no content, credentials, user identifiers or key material):

```json
{"v":1,"kind":"sync.changed","position":"184239"}
```

Channel: `/matrix/changes`, namespace `matrix`. Use one global channel initially; every environment subscribes once. Treat position as a hint, never as a replacement for a consistent database read. Coalesce notifications when many commits arrive together.

The Rust Event Function reads stream records and dispatches each independent effect (AppSync publish, enqueue federation work, push work). Publish via SigV4-signed `POST https://<event-api-host>/event` with a `channel` and `events` array of JSON-encoded strings, respecting AppSync batch limits [A6]. Check individual publish failures even for a successful HTTP response. Mark each effect successful only after the downstream acknowledgement; duplicate effects are safe via durable idempotency or hint semantics. Enable partial batch failures, retries, alarms, and an on-failure destination. Stream retention is finite (24 hours); retain durable outbox items until effects are dispatched and use a scheduled sweeper against an indexed pending/due partition to repair missing or expired stream work. Do not perform a continuous database polling loop.

### 5.2 Subscriber

Each Web Function environment starts one Rust subscriber task on first need, with shared connection state and a Tokio `watch` channel carrying a monotonic *local notification generation*. Use one AWS credential provider and fresh SigV4 signatures for WebSocket handshake/subscription. Follow the AppSync Events protocol [A5], not the GraphQL subscription protocol:

- Connect to the real-time endpoint using the prescribed subprotocol and base64url authorization envelope; sign against the HTTP event API host as documented, include session token for temporary credentials.
- Send `connection_init`, wait for `connection_ack`, subscribe to `/matrix/changes`, wait for `subscribe_success` before treating it as ready.
- Decode data events and signal `watch` by incrementing generation. Track heartbeat/keepalive deadlines. AppSync sends keepalives around 60 s and closes long-lived connections by 24 h; reconnect using capped exponential backoff and jitter. Use bounded buffers and no busy waiting.
- Wake pending syncs on connection loss/recovery and after successful resubscription. No replay is assumed from AppSync. If subscription setup fails, continue correct bounded long polling with a final database read and retry subscription separately; avoid repeated immediate wakeups while disconnected.
- Do not keep environments running through deliberate artificial HTTP requests. AWS can terminate idle environments; reconnect when needed.

Use IAM-only authorization. The Web role receives `appsync:EventConnect` and `appsync:EventSubscribe` scoped to API/namespace where supported; dispatcher receives `appsync:EventPublish` only. Clients never see AppSync credentials or endpoints. Verify IAM policies with negative tests.

### 5.3 Classic sync algorithm

`GET /_matrix/client/v3/sync?since=<opaque>&timeout=30000`

Initial sync returns immediately with authorized state, recent timelines and device/account data. Incremental sync returns immediately when relevant changes exist; otherwise holds the HTTP response until a hint, disconnect, applicable expiry or deadline. The client reconnects normally after a response. No HTTP chunked heartbeat is needed for JSON `/sync` responses.

Illustrative Rust-style pseudocode (not compilable):

```rust
async fn sync(req: SyncRequest, app: &App) -> Result<SyncResponse> {
    let session = app.authenticate_strong(&req).await?;
    let cursor = app.tokens.verify(req.since, &session)?;
    app.inbox.acknowledge_from_cursor(&session, &cursor).await?;
    let deadline = clamp_timeout(req.timeout, app.sync_max_wait);
    app.notifier.ensure_started(); // does not wait forever for AppSync
    let mut changes = app.notifier.subscribe();
    loop {
        // Observe/latch generation BEFORE reading durable data.
        changes.borrow_and_update();
        let h = app.store.committed_watermark_strong().await?;
        let result = app.sync_engine.build_as_of(&session, &cursor, h).await?;
        if result.has_relevant_changes() || req.is_initial() || deadline.expired() {
            app.revalidate_session_and_visibility(&session, &result).await?;
            return Ok(result.response);
        }
        // watch.changed resolves immediately if a notification arrived during reads.
        // Release response buffers/room data before waiting.
        drop(result);
        tokio::select! {
            _ = changes.changed() => {},
            _ = sleep_until(deadline) => {},
            _ = request_cancelled() => return Err(Cancelled),
        }
        // Always re-read even after timeout or subscriber recovery.
    }
}
```

Keep the watch sender alive for the environment lifetime so a closed sender cannot cause a spin. Integrate a timer for the next relevant typing expiry; the deadline is the minimum of request deadline and such an expiry. Use a monotonic clock for local waits. Check session revocation before returning data; revocation itself generates a hint. Revocation/visibility cannot depend on eventual caches. Use request-drop/cancellation detection and cleanup so abandoned clients do not leak tasks or permits. Authentication and final checks must follow Matrix semantics; do not delete valid history that the user remains entitled to receive after leaving.

**Lost-wakeup invariant:** register or observe a latched watch generation before checking DynamoDB; a commit racing the read must either be visible in the snapshot or wake the request. Even if publication fails, timeout/reconnect rechecks authoritative state. Duplicate or out-of-order hints cause at worst extra reads, never duplicated durable events or cursor regression.

### 5.4 Sync tokens and response assembly

Use opaque HMAC-authenticated, versioned tokens containing user/device binding, stream cursors, and epoch/key identifier; rotate signing secrets while retaining old validation keys. Do not expose private data in tokens; use AEAD or server-side opaque IDs if payload needs confidentiality. Use separate signed pagination tokens for `/messages`, history contexts, and Sliding Sync positions. Tokens must work across revisions and environments. Do not use timestamps alone.

Build full protocol-correct `rooms.join/invite/leave/knock`, timeline (`limited`, `prev_batch`), state or `state_after` as requested, summary, membership/lazy loading, unread counts, receipts/ephemeral, presence (if supported), account data, `to_device`, `device_lists.changed/left`, one-time-key counts and unused fallback types. Implement filter semantics, initial versus incremental behavior, room visibility, history access, forgotten rooms, redactions, and client transaction IDs in unsigned data only for the entitled sender. If a timeline is limited, provide backpagination and appropriate state; to-device delivery must not be dropped under the same timeline limit.

Fast path for no changes: strongly read committed head, check whether token already covers it; avoid reading room state or keys again unless required by protocol, expiry, session or key-count semantics. Optimize correctness-preserving reads, not by lengthening client-requested timeouts or treating AppSync as durable state.

### 5.5 Native Simplified Sliding Sync

Implement MSC4186 on the same sync engine. Support the currently deployed unstable route `POST /_matrix/client/unstable/org.matrix.simplified_msc3575/sync` and capability flag `org.matrix.simplified_msc3575` only after conformance; use the exact accepted proposal and current Element X/Synapse client behavior for any additional negotiated features [M5]. No obsolete MSC3575 proxy.

Persist connection-specific state keyed by user/device/connection ID, including cursor, list ranges/windows, room subscriptions, previously delivered room state, extension positions and revision. Use conditional updates or durable idempotent results for concurrent/retried requests; never rely on process memory. Implement connection reset/unknown-position behavior, list changes, required state, timeline limits, account-data, receipts, typing, E2EE and to-device extensions. Sliding Sync and classic sync share the same durable device acknowledgement semantics; test clients switching between them.

## 6. Matrix event engine and room semantics

A Matrix room is a DAG of authenticated events, not a centralized append-only chat list. Local linear timeline order is a projection of the graph. Federated homeservers may concurrently extend different graph branches. Room-version-specific authorization and state resolution are essential even for a two-user encrypted room.

### 6.1 Protocol primitives

Create a room-version registry around Ruma's supported rule sets. Use `ruma-signatures` for canonical JSON, content/reference hashes, signing and verification, and `ruma-state-res` for supported authorization/state resolution. Validate crate behavior using official vectors and independent homeserver tests; do not assume Ruma performs every check needed for event ingestion. Provide explicit room-version-dependent operations: PDU schema, event/room ID derivation, auth-event selection, auth against state, redaction, state resolution, signature/hash requirements and membership rules. Room versions 6–12 must be implemented with their actual rule differences, including v12 hash-derived room IDs, creator authority and state resolution v2.1 [M3,R1].

Validate identifiers, canonical JSON constraints, duplicate keys, integer ranges, complete signed event size (normally 65,536 canonical bytes), content and schema, graph references and per-version limits. Reject malformed untrusted events before expensive traversal. Keep event content and signatures distinct from local unsigned metadata. Preserve unknown event types and allowed fields according to Matrix extensibility; do not create an allowlist that breaks federation or verification.

### 6.2 Local creation/send transaction

1. Authenticate user/device and validate path, content and transaction ID; check idempotency using the correct Matrix access-token/endpoint scope. A retry must return the same event ID even on a different environment. Same transaction ID with different payload must not create an additional event.
2. Load room version, revision, current resolved state and forward extremities. Verify membership/power and relevant permission, guest/ACL/policy restrictions. Build correct auth and predecessor references, event depth, sender, origin timestamp, state key where applicable, and all room-version-required fields.
3. Apply canonical JSON, content hash, reference hash/event-ID derivation, redaction and signatures in the order required by the room version. Validate local event using the same authorization engine used for remote events.
4. Compute state-before/state-after, graph updates, membership/destination projections, relation/redaction indexes, sync changes, federation intents and outbox.
5. Commit atomically under optimistic room revision and sync-head CAS. Return event ID after commit; dispatch out of band. For CAS loss, rebuild and reauthorize the unsent local candidate against fresh state.

`/createRoom` must follow spec-defined initial event ordering and version rules, including creation, creator join, power levels, initial state, preset/name/topic, and invitations. Insert/normalize the encryption state before invitations and before exposing a usable conversation room. Reject contradictory encryption settings rather than create an accidental unencrypted conversation. Handle v12 creator/additional-creator rules and tombstone power level requirements. Preserve public-room preset semantics when applicable, and do not mistake spaces for ordinary conversation rooms. For multi-event creation, stage objects and publish the complete room plus membership indexes atomically; recover abandoned staging.

### 6.3 Receiving a remote PDU

Authenticate the federation request, then independently validate each PDU. Retrieve the required signing keys and verify signatures, hashes and event/room version rules (apply specification redaction behavior on hash mismatch where mandated). Resolve missing auth events and predecessors using permitted federation endpoints. Validate the received event against its auth events and state before the event, reconstruct state from predecessor branches, and apply the Matrix current-state/soft-failure rules. Resolve competing state with the exact room-version algorithm. Update extremities and local current state only as appropriate to its processing status.

Record accepted events, rejected events, outliers, soft failures and backfilled history with their distinct semantics. Not every graph event is visible in incremental timelines. Never convert an outlier or rejected event into accepted history merely because its signature is valid. Never substitute a last-write-wins timestamp, DynamoDB conditional update, or arrival ordering for state resolution.

Bound remote fetching, graph recursion, auth-chain size and memory use. Detect cycles and malformed graph references. For missing dependencies requiring substantial work, stage durable pending ingestion with explicit status and a repair job; return the protocol-prescribed acknowledgement/error only when the event has reached the required processing state. Do not acknowledge success just because a queue message exists.

### 6.4 Room state, access and history

Implement creation, membership (invite/join/leave/ban/knock, restricted join rules), power levels, history visibility, encryption, names/topics/avatars, canonical aliases, guest access, server ACLs, tombstones/upgrades, spaces and policy-server requirements applicable to the advertised version. Use state groups to enforce authorization at each relevant event and resolved current state. Maintain local-user membership and remote destination projections transactionally or through committed manifests.

Every `/event`, `/messages`, `/context`, `/state`, relation/thread, sync and federation history request must check visibility for the specific event and requester. Current membership alone is insufficient; historical membership and history-visibility settings determine access, including permitted history after leaving. Never expose rejected events, private receipts, another user's account data or unentitled device keys. Do not federate local-only room data.

Implement room timeline pagination with stable tokens and bounded query ranges. Backfilled events must be placed according to protocol history semantics without skipping forward sync changes. Implement state snapshots/deltas, lazy membership, room summaries, aliases, directory visibility, receipts, unread counts, edit/reaction/thread aggregation, and redaction of affected relation indexes. Only plaintext metadata allowed by Matrix (for example clear `m.relates_to`) can be aggregated in E2EE rooms; the server cannot inspect the encrypted body.

## 7. End-to-end encryption

### 7.1 Default policy

All locally created conversation rooms, including direct messages, default to Megolm encryption. Inject `m.room.encryption` as an initial state event with empty state key before invitations and messages:

```json
{
  "type": "m.room.encryption",
  "state_key": "",
  "content": {
    "algorithm": "m.megolm.v1.aes-sha2",
    "rotation_period_ms": 604800000,
    "rotation_period_msgs": 100
  }
}
```

Honor Matrix room-version and encryption-state rules. Protect default encryption from inadvertent disabling or conflicting initial state. Clients perform encryption and session rotation, including membership/device changes. Reject ordinary plaintext local conversation message sends to encrypted rooms when enforcing the configured policy, while allowing required plaintext state, metadata, permitted relation/event types and protocol flows. Do not reject valid federated events solely because local room-creation policy differs from the remote room's rules. No private device identity key, room decryption key, backup recovery key or attachment key may be generated or held in plaintext by the server. E2EE protects message contents, not all metadata (membership, times, routing, public keys and some relation metadata remain visible).

Example policy:

```yaml
encryption:
  default_enabled: true
  allow_unencrypted_local_conversations: false
  allow_joining_unencrypted_remote_rooms: true
```

### 7.2 Key and device API inventory

Paths are relative to `/_matrix/client/v3`.

| Endpoint | Methods/behavior |
|---|---|
| `/keys/upload` | POST signed device keys, one-time keys, fallback keys; return counts |
| `/keys/query` | POST local and remote device/cross-signing keys, failure map |
| `/keys/claim` | POST atomically consume one-time keys; correct fallback behavior; remote claims |
| `/keys/changes` | GET device-list changes between tokens |
| `/keys/device_signing/upload` | POST public cross-signing keys; UIA as specified |
| `/keys/signatures/upload` | POST valid signatures, per-key failures |
| `/sendToDevice/{eventType}/{txnId}` | PUT encrypted/direct device events, wildcard device expansion, durable local/remote work |
| `/devices`, `/devices/{deviceId}` | GET lists/record; PUT metadata; DELETE device and sessions |
| `/delete_devices` | POST batch removal with UIA |
| `/room_keys/version` | GET active backup, POST create new version |
| `/room_keys/version/{version}` | GET/PUT/DELETE version metadata |
| `/room_keys/keys` | GET/PUT/DELETE all keys for specified version |
| `/room_keys/keys/{roomId}` | GET/PUT/DELETE room keys |
| `/room_keys/keys/{roomId}/{sessionId}` | GET/PUT/DELETE session record |

Use client-side public-key/signature validation where appropriate, enforce user/device ownership and verify required signatures. Never replace identity keys for an existing device with inconsistent data silently. Device IDs and access-token/device binding are durable. Device creation, deletion, key changes, fallback usage and cross-signing changes generate the correct sync/device-list updates and federation work.

### 7.3 One-time and fallback keys

Index available keys by device and algorithm. A claim transaction conditionally deletes or marks the selected available one-time key as consumed, updates accurate counts, and returns it only after commit. Concurrent claims must never return the same one-time key as newly consumed. Idempotent retries and ambiguous transaction outcomes require durable results where the protocol supplies a transaction identity; distinguish new claim requests without identity from true retries. Implement reusable fallback keys, used/unused state, replacement and counts exactly as specified. `device_one_time_keys_count` and `device_unused_fallback_key_types` must be accurate in sync and key upload responses.

### 7.4 To-device delivery (critical)

`/sendToDevice` is the transport for encrypted Olm key sharing, verification, requests, secret sharing and other device events. Expand wildcard `*` to the eligible current devices according to protocol; deduplicate request transaction ID and each recipient delivery. For local destinations, commit inbox items and delivery heads before acknowledging. For remote destinations, commit durable federation intent and deliver `m.direct_to_device` EDUs with stable message IDs; deduplicate received messages according to federation rules. Keep raw event content opaque and enforce sender/destination isolation.

Each device inbox has ordered delivery and acknowledgement cursors. A response includes only the selected pending messages and advances its token to their last safely represented position. Delete/compact only after a subsequent valid sync request acknowledges a token covering those messages, not when an HTTP response is sent. A dropped response must not lose keys. Acknowledgement is conditional and monotonic, bound to the right user/device and compatible with classic and sliding sync. Concurrent sync requests must not cause lost or prematurely acknowledged messages; test competing positions and replay. Do not apply short arbitrary TTLs to unacknowledged encryption-key messages. Handle device deletion as an explicit lifecycle operation.

### 7.5 Cross-signing, verification, backups

Store public master, self-signing and user-signing keys and valid signatures with the correct visibility (do not expose private/user-signing information to unintended callers). Support replacing keys under UIA, updating signatures and propagating relevant public cross-signing state. SAS and QR verification events are interpreted by clients; relay them correctly without server involvement in the cryptographic exchange. Implement account-data APIs for Secret Storage and encrypted secret records, including key IDs/default key metadata.

Key backups store encrypted sessions and algorithm/authentication metadata. Support multiple versions, current-version selection, correct per-session replacement preference rules, consistent counts and ETags, concurrent uploads, deletes and recovery. Large requests require bounded batching and correct partial/atomic semantics; never commit a backup version count before the underlying keys are durably represented. Never interpret backup ciphertext or handle the recovery secret. Test restoring encrypted history in a new device using a real client.

### 7.6 Federated E2EE

Implement federation user-device queries, key query/claim and EDUs for device-list changes, signing-key updates and direct-to-device delivery. Track shared encrypted-room membership and subscribed remote users. Validate remote keys and user/server ownership, handle stream IDs, gaps and out-of-order device-list updates by refetching authoritative device lists. Propagate device removal and cross-signing changes. Report per-server failures according to Matrix; do not silently return empty success for unreachable remote keys. Encrypted room PDUs are otherwise ordinary signed room events. Federation test cases must prove both directions of encrypted message and attachment exchange, device verification and key sharing against Synapse.

## 8. Client-server API coverage and authentication

Build routes from Ruma request/response types and official v1.19 endpoint definitions. Include required version negotiation, status codes, `M_*` error bodies, CORS/preflight, percent-encoding, UTF-8/identifier validation, JSON schema and size limits, pagination, user-interactive authentication and rate limiting. Preserve unknown fields where the protocol permits them. Do not claim full specification conformance until the endpoint inventory and semantics have been audited. Do not advertise unsupported capabilities or return empty fictitious success responses.

### 8.1 API inventory

Except for fully qualified routes and explicitly versioned media endpoints, the following are relative to `/_matrix/client/v3`. Implement the actual HTTP verbs and paths from [M1], including all mandated endpoints that are not enumerated here. Audit deprecated endpoints included in any advertised specification version and support them as required by the spec.

| Area | Routes / functionality |
|---|---|
| Discovery | `/.well-known/matrix/client`, `/.well-known/matrix/support`, policy-server discovery as applicable, `/_matrix/client/versions`, `/capabilities` |
| Authentication | `/login` GET/POST, `/register`, `/register/available`, registration-token validity, `/refresh`, `/logout`, `/logout/all`, `/account/whoami`, `/account/password`, `/account/deactivate`, applicable token/UIA endpoints |
| Profile | `/profile/{userId}` and fields, `/user_directory/search` |
| Rooms | `/createRoom`, `/join/{roomIdOrAlias}`, `/rooms/{roomId}/join`, leave/invite/kick/ban/unban/forget, knock, `/joined_rooms`, `/rooms/{roomId}/members`, joined members, state, upgrade |
| Events | `/rooms/{roomId}/send/{eventType}/{txnId}`, `/rooms/{roomId}/redact/{eventId}/{txnId}`, `/rooms/{roomId}/event/{eventId}`, messages, context, relations, threads, timestamp lookup and reports |
| Sync | `/sync`, native Sliding Sync route, `/user/{userId}/filter`, pagination endpoints |
| Account data | `/user/{userId}/account_data/{type}`, room account data, tags, ignore lists, `m.direct`, secret storage |
| Presence/ephemeral | `/presence/{userId}/status`, `/rooms/{roomId}/typing/{userId}`, receipts and `/read_markers` |
| Directories | `/directory/room/{roomAlias}`, room visibility, `/publicRooms`, `/rooms/{roomId}/hierarchy`, mutual rooms where required |
| Encryption | All §7 key/device/backup endpoints and sync extensions |
| Notifications | `/pushrules/...`, `/pushers`, `/pushers/set`, `/notifications` |
| Media | All applicable §10 content repository endpoints |
| Administration | Separate administrator interface/CLI for account provisioning, moderation, quotas and recovery; never expose admin operations to ordinary tokens |

Return appropriate unsupported responses for optional excluded features, usually `M_UNRECOGNIZED` where specified. For required but intentionally constrained features (e.g. registration disabled), return the specified error or empty response only when allowed. Server-side search cannot index E2EE ciphertext as plaintext; implement required search semantics for accessible unencrypted data or return supported errors/constraints per API. Do not claim a client compatibility level solely from `/versions` output.

### 8.2 Accounts, sessions and UIA

Persist stable Matrix IDs (`@localpart:server`), normalized according to identifier rules, password hashes, profile and account status. Use Argon2id with secure salts and configurable audited work factors. Bound concurrent password hashing with a semaphore because Argon2 deliberately consumes memory; do not reduce it to an unsafe work factor to meet idle cost goals. Rate-limit login, registration and credential recovery.

Generate cryptographically random opaque access/refresh tokens; store cryptographic hashes, user/device associations, expiry and revocation status, not plaintext tokens. Implement refresh rotation, replay behavior, device creation/reuse, soft logout, password changes, logout-all and account deactivation per Matrix. Device deletion revokes affected sessions and emits device-list changes. Strongly validate tokens and security revision before returning private data. Do not accept arbitrary user IDs in account-data paths without matching authentication. Avoid placing tokens in URLs/logs; handle legacy query-string tokens only as required by the advertised baseline.

UIA sessions are durable, expiring, tied to user/device/operation and validated request parameters. Complete required stages for sensitive operations such as password changes, device deletion and cross-signing replacement. Do not let a completed UIA session authorize a different sensitive action. Registration is closed unless an administrator creates the account or provisions a limited-use registration token. Test account locking/suspension behaviors and standard client sign-in flows.

## 9. Server-server federation

### 9.1 Stable identity and discovery

The logical Matrix server name is permanent and independent of the AWS endpoint. Example placeholders:

```text
server_name = example.com
api_hostname = matrix.example.com
user_id = @alice:example.com
```

Serve `https://example.com/.well-known/matrix/server` as `{"m.server":"matrix.example.com:443"}` and `https://example.com/.well-known/matrix/client` as `{"m.homeserver":{"base_url":"https://matrix.example.com"}}` with the required content type/CORS and appropriate caching. Configure HTTPS DNS, certificates and delegation for both domains. Port 443 is sufficient with this delegation; no dedicated 8448 listener is required for the example. Never change server identity on deployment/region changes. Implement outbound discovery according to the full Matrix algorithm: explicit ports/IPs, well-known, SRV/DNS, SNI/Host, caching, TLS checks and allowed fallback. Treat remote server names as untrusted.

### 9.2 Server signing key and request authentication

Generate persistent Ed25519 signing key(s) with key IDs such as `ed25519:initial` as a controlled bootstrap operation. Store protected in Secrets Manager, with KMS encryption and tightly scoped read permissions. Do not generate one key per environment, embed in code, put in OpenTofu state, or reuse it as sync-token HMAC secret. Store public current and historical keys, validity/expiry metadata, and perform controlled rotation and secure backups. Use Ruma signing primitives with known test vectors.

Implement `GET /_matrix/key/v2/server` and key query/notary APIs as required. Return signed key responses and verify remote signed key material and validity using the specification's rules. Use bounded caches of verified remote keys; refetch unknown/expired keys. Distinguish historical event validation from current request authentication. Do not trust arbitrary remote key responses without the required validation.

Sign outbound Matrix federation HTTP requests using canonical JSON over the required method, request URI, origin, destination and JSON content. Transmit standard `Authorization: X-Matrix ...` headers. Verify incoming authorization header(s) and body against the exact request target, destination logical server and verified public key. TLS alone does not authenticate federation origin. CloudFront must preserve escaped path and query, viewer authorization and content. Verify with cross-server tests, including encoded room IDs and query parameters. Keep federation auth separate from client Bearer token auth.

### 9.3 Federation route inventory

Routes below are under `/_matrix/federation` unless stated otherwise. Use the version and methods from [M2]; support older variants only where required by the supported protocol versions/room versions and tested. In particular, don't assume all v1 join/leave endpoints are current.

| Purpose | Route |
|---|---|
| Identify server | `GET /v1/version` |
| Receive transactions | `PUT /v1/send/{txnId}` |
| Retrieve event/auth | `GET /v1/event/{eventId}`, `GET /v1/event_auth/{roomId}/{eventId}` |
| Historical state | `GET /v1/state/{roomId}`, `GET /v1/state_ids/{roomId}` |
| History repair | `GET /v1/backfill/{roomId}`, `POST /v1/get_missing_events/{roomId}` |
| Join | `GET /v1/make_join/{roomId}/{userId}`, `PUT /v2/send_join/{roomId}/{eventId}` |
| Invite | `PUT /v2/invite/{roomId}/{eventId}`, applicable older form |
| Leave | `GET /v1/make_leave/{roomId}/{userId}`, `PUT /v2/send_leave/{roomId}/{eventId}` |
| Knock | `GET /v1/make_knock/{roomId}/{userId}`, `PUT /v1/send_knock/{roomId}/{eventId}` |
| Directory/profile | `GET /v1/query/directory`, `GET /v1/query/profile`, public rooms, hierarchy |
| Remote device list | `GET /v1/user/devices/{userId}` |
| Public keys | `POST /v1/user/keys/query`, `POST /v1/user/keys/claim` |
| Media | `GET /v1/media/download/{mediaId}`, `GET /v1/media/thumbnail/{mediaId}` |
| Other | Timestamp lookup, third-party invite exchange, policy server and required supported-version endpoints |

Implement full federation response/error semantics, PDU and EDU size/count limits, signature checks, ACLs, visibility restrictions, request limits, room-version negotiation, missing event handling and retry behavior. A server that is not entitled to a room's history must not receive it via backfill or state retrieval.

### 9.4 Inbound transactions

Persist a deduplication record keyed by `(origin, txn_id)`, binding a request digest and status/progress to its final result. Concurrent retries use a conditional claim/lease with fencing; an expired lease permits recovery without duplicating committed PDUs/EDUs. Validate authenticated origin and claimed sender fields as required. Process each PDU via §6.3, each EDU via appropriate semantics. Return the specified per-PDU result, including individual errors. Persist final transaction response so a lost HTTP response can be reproduced. Do not accept unchecked events, and do not use a generic 200 response for all transactions.

Unknown EDUs are handled as specified. Implement `m.direct_to_device`, `m.device_list_update`, `m.signing_key_update`, `m.receipt`, `m.typing` and applicable presence and device updates. Typing/presence can be lossy and expiring; E2EE to-device delivery requires durable handling, stable message IDs and deduplication. Do not federate private receipts/account data.

### 9.5 Outbound federation

Local room changes commit durable destination fan-out intent with the room event. Determine the eligible destination server set from room membership/ACL and protocol rules at the relevant event, not merely the current room name or latest mutable membership map. For small rooms, write destination work in the same transaction. For large fan-out, commit an immutable destination manifest and durable fan-out progress so every eligible destination is eventually scheduled.

Use SQS FIFO `MessageGroupId` based on a collision-resistant encoding of destination. Queue entries are work hints; DynamoDB is the durable delivery ledger. Maintain per-destination transaction state and conditional leases/fencing so only one active ordered transaction is sent per destination when required. The worker:

1. Claims due pending work and rechecks delivery/ACL state; selects PDUs and EDUs within spec transaction limits.
2. Persists stable transaction ID, serialized payload and included work IDs before first send. Retries reuse the exact logical transaction rather than generating a new ID.
3. Resolves destination, signs HTTP request and sends `PUT /v1/send/{txnId}` under bounded network deadlines. Do not keep a web request open for unrelated outbound delivery.
4. Parses transaction response and per-PDU errors. Mark accepted work, classify terminal rejection vs transient failure, and schedule required repair/retry without losing pending data. A successful HTTP response is not blanket PDU acceptance.
5. Releases/fences lease and schedules further work. Use jittered backoff for offline/rate-limited destinations, honoring retry guidance. Do not sleep in a billed Event Function for long retry delays.

Use durable `RetryDue` records and EventBridge Scheduler for delayed wakeups beyond SQS delay limits. A low-frequency recovery scan of due buckets handles worker/queue failures. SQS FIFO dedup windows and retention are not indefinite; never use them as the only record of work. A failed/poisoned destination should not block unrelated destinations, nor permanently block its own FIFO group: record durable retry state, remove acknowledged trigger and reschedule. Keep dead-letter queues and operator replay tooling. Preserve pending encryption and PDU work during remote downtime.

### 9.6 Remote joins, repair and room complexity

Implement full-state federation join first: discover candidate servers, request a join template, verify its constraints, sign the membership event, submit it, validate returned state and authorization chain, reconstruct graph and persist a complete room/membership manifest, initialize device tracking, then expose to sync. Implement remote invite/knock/leave similarly using required signed membership exchanges. Handle restricted joins and authorizing membership correctly. Do not claim success for incomplete state. Large-state joins require streaming/chunked parsing and staged durable state; use bounded memory, explicit deadlines and resumable fetch where protocol permits. A client-visible join must follow the protocol response and durability requirements even if internal workers assist it. Partial-state joining is not part of the initial baseline; do not advertise it without implementing its constraints and eventual completion.

Repair missing auth/predecessor chains, fetch state/state IDs and backfill from authorized peers. Reprocess pending events idempotently when dependencies arrive; cap traversal, request concurrency, bytes and retry budgets. Record terminal failures for operator inspection. Large active public rooms can overwhelm the low-cost target: allow configurable admission/room-size limits, use protocol-correct errors and never silently discard accepted events. Bound inbound federation independently from local sync so a malicious or busy remote server cannot starve local messaging.

## 10. Attachments and content repository

Use private S3 media objects, not DynamoDB binary blobs. A standard client encrypts file bytes locally in E2EE rooms, uploads ciphertext to the standard Matrix endpoint, receives `mxc://<server>/<media_id>`, and includes the file-decryption descriptor inside its encrypted room event. Server-side S3 encryption (SSE-S3) is additional infrastructure protection, not Matrix E2EE.

### 10.1 Required interfaces

Implement the content repository in [M1,M2], including:

```text
POST /_matrix/media/v3/upload
POST /_matrix/media/v1/create
PUT  /_matrix/media/v3/upload/{serverName}/{mediaId}
GET  /_matrix/client/v1/media/config
GET  /_matrix/client/v1/media/download/{serverName}/{mediaId}
GET  /_matrix/client/v1/media/download/{serverName}/{mediaId}/{fileName}
GET  /_matrix/client/v1/media/thumbnail/{serverName}/{mediaId}
GET  /_matrix/federation/v1/media/download/{mediaId}
GET  /_matrix/federation/v1/media/thumbnail/{mediaId}
```

Implement the precise upload/create/config paths and errors of v1.19 plus any mandatory deprecated forms. Newly uploaded/cached content must not be exposed via frozen unauthenticated legacy downloads. On remote fetch try authenticated federation media first, falling back to legacy endpoints only under the specification's permitted conditions. Implement the prescribed multipart federation response and permitted redirect handling; do not replace it with arbitrary S3 URL JSON.

### 10.2 Storage lifecycle

- Authenticated upload/create reserves a cryptographically random opaque media ID and quota with a conditional DynamoDB record (`pending`, owner, expiry). Verify ownership and use-once constraints on subsequent upload.
- Stream raw request body to S3 using bounded buffers and multipart if needed. Enforce actual streamed byte count, content type and size limits rather than trusting `Content-Length`. Verify upload completion and integrity; commit metadata/object reference and `ready` status before returning `mxc://`. No AWS credentials or custom presigned upload workflow required by clients.
- Interrupted uploads abort multipart work and leave recoverable pending state; maintenance deletes expired uncommitted reservations and orphan objects only after safe reference checks. Enforce user/storage quotas.
- Serve authenticated downloads via streaming Rust/S3 with correct headers and content disposition. Prevent MIME sniffing and active content execution; use isolated content handling for untrusted files. Respect protocol media authorization (authenticated media is not necessarily room-member ACL media; don't promise room-only access to MXC URLs). Never leak S3 credentials, raw storage paths or decryption secrets.
- For remote attachments resolve MXC origin, authenticate federation request, enforce remote response byte/deadline limits, validate response/redirect destination and cache privately. Deduplicate concurrent fetches with durable ownership or bounded single-flight coordination. Do not permit arbitrary URLs in MXC resolution.
- Encrypted attachments cannot be server-side thumbnailed. Relay original encrypted bytes and separately uploaded encrypted thumbnails. Generate bounded thumbnails for permitted unencrypted media such as avatars, using an isolated Event Function and decompression limits if necessary.

Start with a 50 MiB target upload limit; advertise only the limit proven through actual CloudFront -> Web Function -> Rust -> S3 tests (G0). The target is not an assertion of AWS body-streaming capacity. Test large uploads, interrupted streams and slow consumers. Avoid logging filenames/content or retaining full attachment bodies in memory. Set S3 lifecycle rules for aborted multipart uploads and eligible remote-cache objects, not blanket deletion of local media.

## 11. Ephemeral state, notifications and excluded calling

### 11.1 Typing, receipts, presence

Typing state includes user, room, expiry and generation. Start/stop changes are committed to sync and federated as appropriate. Ignore expired records immediately even if DynamoDB TTL has not deleted them. Ensure a client-visible typing-clear occurs: schedule local waiting sync wake at relevant expiry, and/or durable one-shot scheduled expiry job using conditional generation check so an old timer cannot clear a refreshed typing state. Do not rely on TTL deletion timing. Store expiry timestamps durably and use indexed due recovery. Debounce redundant typing changes.

Persist latest read receipts with room/user/type/thread scope; validate event visibility and apply Matrix ordering rules. Store private receipts/read markers separately and never federate them. Update unread counts, thread counts and notification projections correctly. No per-second presence writes merely because a client is polling. Implement compliant presence behavior with configurable minimal/disabled broadcasting where allowed; account for client-supplied `set_presence` and supported API semantics.

### 11.2 Mobile push

Background mobile apps may not maintain HTTP long polls. Implement Matrix pusher registration, removal, push-rule evaluation and notification counts; store user/device-specific pusher data. A committed eligible event writes a durable push job. Worker sends Matrix push gateway requests [M6] with privacy-preserving encrypted-message fields such as event ID and counts where supported. Clients use their existing registered gateways (APNs/FCM delivery through gateway), not a proprietary notification service. Validate gateway URL/destination against SSRF rules, apply retries and idempotent logical notifications, delete rejected pushers as prescribed. Do not attempt to inspect encrypted message bodies. Respect muted rooms, ignored senders, notification rules and multi-device behavior.

### 11.3 No call service

Do not deploy TURN/STUN servers, MatrixRTC, LiveKit, media relays or call-specific push infrastructure. Do not advertise unsupported call services and return appropriate errors from optional call endpoints. Existing clients may still display call buttons or use external services; encrypted events are opaque, so the server cannot guarantee that no client ever transmits call signalling. Preserve valid Matrix extensibility and federation rather than rejecting all unknown events.

## 12. OpenTofu infrastructure and deployment

### 12.1 Infrastructure ownership

Use OpenTofu HCL with pinned versions and provider lock files. Build artifacts outside resource provisioning in a reproducible CI job, upload/reference immutable S3 object versions and digests in OpenTofu-managed deployment resources. OpenTofu owns all resource lifecycle, dependencies, policies, configuration, revision weights and environment-specific outputs. Do not create resources ad hoc from application startup or rely on manual console changes. Separate dev/staging/prod accounts or state/roles. Use an encrypted, versioned S3 state backend with supported state locking; bootstrap the state bucket in a separate OpenTofu stack and protect it against accidental destruction. Do not put raw signing keys, passwords or sync secrets in state or variables (marking a variable sensitive only hides its display).

**Provider capability gate:** Lambda Web Functions use the newer `lambda-web` APIs, not `aws_lambda_function` or Lambda function URLs. Current provider coverage for Web Functions and CloudFront's new OAC signing behavior has not been verified. During G0 inspect the actual pinned provider schemas (e.g. `tofu providers schema -json`) and upstream API availability. Use proper native OpenTofu-compatible provider resources for supported services. If the installed AWS/AWSCC provider does not expose a required resource/property, implement a narrow OpenTofu-compatible provider extension for the missing AWS control-plane lifecycle, using the documented APIs [A7,A8]. It must implement create/read/update/delete, import, waiter handling, drift detection, idempotent creation, immutable revision replacement, dependency outputs and safe deletion, with acceptance tests. Keep the provider source/version pinned in the repository; this is deployment tooling, not an alternative homeserver runtime. No one-off `local-exec` script pretending to be a fully managed resource, no unsupported guessed resource types, no CDK/Terraform CLI fallback. If provider support/extension cannot be completed, report a deployment blocker.

### 12.2 Resource/module inventory

| OpenTofu module | Managed resources |
|---|---|
| `bootstrap` | State bucket/locking, deployment roles, artifact bucket with versioning and Lambda service-principal read policy |
| `storage` | DynamoDB tables/indexes/Streams, point-in-time recovery, TTL only for appropriate data, S3 media/blob buckets, lifecycle and access policies |
| `identity` | Execution roles and scoped policies per function; Secrets Manager containers and KMS protection; no secret values in state |
| `realtime` | AppSync Event API, namespace `matrix`, IAM connect/subscribe/publish rules |
| `workers` | Rust Event Functions, Streams event source mapping/filtering, SQS queues/DLQs, retry and maintenance scheduler, worker limits |
| `web` | Lambda Web Function, immutable revision and S3 version, HomeRegion endpoint, IAM auth, scaling/throttling and traffic weights |
| `edge` | CloudFront distributions/origins, Web Function OAC and scoped resource policy, ACM certificate(s), Route 53 or declared DNS integration, well-known discovery, optional WAF |
| `observability` | Log retention, CloudWatch alarms, budgets/alerts, dashboards and tags |

Provide config variables for permanent server name, public API hostname, region, artifact digest/version, endpoint limits, upload limit, table naming, registration and encryption policy, storage budgets and alarm contacts. Validate region availability for Web Functions and AppSync Events. Use no VPC connector. The Web Function default runtime/limits are from §3.4. Workers use native Rust ARM64 Event Functions with separately measured memory/timeouts, reserved concurrency and bounded batch sizes. Use the lowest safe worker capacity, not a hard-coded huge memory size.

### 12.3 Edge and authorization

Use an IAM-authenticated (`IamAuth`) Web Function endpoint behind CloudFront with Lambda origin access control `always-amz-auth`, regional SigV4 and source-ARN-restricted `lambda:InvokeWebFunctionEndpoint` resource policy [A10]. This is the Web Function-specific OAC mode that preserves the viewer's `Authorization` header. Do not use the older Lambda function URL OAC behavior or require clients to calculate AWS payload signatures. Matrix application authentication remains in Rust.

Configure API cache policy with all TTLs zero and `Authorization` forwarded as required by the OAC integration; forward required request headers/query strings and all supported HTTP methods, use HTTPS origin, preserve escaped URI and body. Do not forward the public viewer Host as the AWS origin Host; use the configured Matrix logical destination for federation signature validation. Disable caching of private/authenticated data and do not leak tokens through access logs. Set the response timeout above maximum held sync wait; test origin retry settings (avoid unexpected replays), streaming and federation. Restrict direct origin invocation and allow only intended CloudFront distribution plus tightly controlled diagnostic roles. Configure CORS for Matrix browser clients without exposing credentials unnecessarily. Serve public discovery documents separately with only appropriate caching.

Enable optional WAF/edge rate limits if abuse risk justifies their additional cost; endpoint caps and application authorization/quotas remain mandatory regardless of WAF. Verify raw request-target preservation and multi-value authorization header handling with real federation peers. If the edge changes signed URI semantics, resolve it within this design before claiming federation works.

### 12.4 Secrets and IAM

Use dedicated roles; trust `lambda.amazonaws.com` as documented [A11]. Web role: required DynamoDB tables/transactions, media/blob paths, signing and token secrets, AppSync connect/subscribe, logs. Dispatcher: Streams read, pending outbox updates, AppSync publish, queue send, logs; no server signing key unless genuinely needed. Federation worker: pending work, room events, signing key, queue, logs. Push worker: only relevant pusher/event state and gateway jobs. Maintenance: explicit cleanup/recovery permissions. Deployment identity has control-plane and `iam:PassRole` permissions separate from execution roles. Limit resource ARNs, prefixes and conditions where supported; validate real policy scopes. Secret creation/rotation occurs through a controlled operator tool or CI secret bootstrap, not plaintext OpenTofu state. Preserve server signing key and history independently from code revisions.

### 12.5 Deployment procedure

1. Build/test release addon and worker binaries for ARM64. Verify ELF architecture, dynamic library requirements, Node-API load and local HTTP integration. Produce immutable ZIPs, hashes, SBOM and provenance.
2. `tofu fmt -check`, `tofu init` with locked providers, `tofu validate`, reviewed `tofu plan`, `tofu apply`. Use versioned artifact references. Wait for Web Function revision and endpoint active states using provider lifecycle. Do not mutate a deployed revision; create a new one.
3. Run smoke/conformance and G0 tests against an isolated staging endpoint, then set production revision weights. Keep old revision/artifacts and compatible data schemas for rollback. Use expand/contract DynamoDB schema changes and versioned token formats, ensuring old/new revisions can run simultaneously.
4. Rollback by changing weights to the last compatible active revision; do not regenerate server identity or delete durable data. Protect production data/identity and media with deletion guards. `tofu destroy` is intended for disposable environments; production teardown requires explicit operator approval and retained backups.

### 12.6 Repository layout and deliverables

```text
Cargo.toml                     # workspace
Cargo.lock
rust-toolchain.toml
crates/
  matrix-protocol/             # Ruma types, event engine, room version rules
  matrix-store/                # storage traits, DynamoDB/S3 adapters, transactions
  matrix-sync/                 # classic and sliding sync, tokens, inboxes
  matrix-auth/                 # client sessions, UIA, device lifecycle
  matrix-e2ee/                 # public key and opaque key-message/backup APIs
  matrix-federation/           # discovery, signing, graph ingress/egress
  matrix-media/                # S3 streaming and remote content repo
  matrix-realtime/             # AppSync protocol and watch notifier
  matrix-web/                  # Axum routes/middleware, application wiring
  matrix-native/               # cdylib, napi-rs start/stop, Tokio lifecycle
  matrix-workers/              # Rust Event Function binaries
bootstrap/
  index.js                     # the only production JS application code
infra/
  modules/                     # OpenTofu HCL, as listed above
  environments/                # dev/staging/prod configs
  provider-extension/          # only if required by G0 provider coverage
scripts/                       # reproducible build/test/admin tooling
spec/                          # upstream endpoint/room-version inventory
migrations/                    # forward/backward-compatible schema changes
tests/                         # unit, integration, Complement and AWS smoke tests
README.md                      # local build, deploy, register first user, operation
```

Use dependency inversion for deterministic local tests. Local test adapters must emulate transaction, cursor and conflict behavior sufficiently for tests; actual AWS integration tests remain mandatory. Deliver build instructions, architecture decision record, schema migration notes, security/operations runbook, restore procedure, test reports, G0 feasibility report and measured monthly usage/cost model. Do not claim deployment or test results unless actually executed.

## 13. Security and privacy

Treat both client and federation interfaces as hostile internet-facing APIs. E2EE does not remove the need for strict server security. Threat model includes unauthorized room history access, forged events, malicious state graphs, token theft, compromised devices, replay, SSRF, media abuse, resource exhaustion and cost amplification.

| Threat | Required control |
|---|---|
| Forged federation request/PDU | Independent request and event signature validation, room-version auth rules, trusted key discovery |
| Replay/retries | Persistent scoped transaction deduplication, conditional updates, stable event IDs |
| Cross-user data disclosure | User/device-bound sessions and cursors, strong authorization, event-time visibility, no shared private caches |
| Stolen credentials | TLS, hashed opaque tokens, refresh rotation, UIA, secure secret management and session revocation |
| Oversized/deep/malicious JSON or graph | Body and canonical event limits, bounded parsing, recursion/graph/network budgets, backpressure |
| Malicious attachments | Streaming size limits, private storage, safe headers, bounded thumbnail decoding, quotas |
| Public origin bypass | CloudFront IAM OAC scoped to distribution/endpoint; deny unsigned direct calls |
| Internal notification spoofing | IAM-only AppSync namespace; no content or keys in notifications |
| Cost amplification | Endpoint/environment caps, rate limits, per-user/origin quotas, bounded worker concurrency, billing alarms |
| Key/database loss | Backup and tested restore, protected identity, PITR and versioned artifacts |

### 13.1 SSRF and network isolation

All federation, key discovery, remote media and push-gateway HTTP clients must use a common hardened resolver/connector. Validate Matrix server names, ports and URL schemes; reject unexpected credentials/URL forms, private/loopback/link-local/metadata and other prohibited address ranges, including IPv4-mapped IPv6 and alternate encodings. Check all DNS answers, bind the chosen validated address to the actual socket connection, preserve the protocol-required Host/TLS SNI and certificate validation, and protect against DNS rebinding. Revalidate every redirect and every subsequent resolution; disable generic uncontrolled redirect handling. Apply connection, response, decompression and total byte limits. AWS Web Function direct public egress is IPv4-only as documented; surface unreachable IPv6-only remote servers appropriately rather than claiming universal connectivity. Do not use the unrestricted AWS SDK HTTP client to fetch arbitrary remote URLs.

### 13.2 Logging and sensitive material

Use structured, redacted logs with correlation IDs, sanitized error class, operation name, timings and aggregate counters. Never log passwords, tokens, authorization headers, server private keys, raw request bodies, to-device ciphertext or backup contents, recovery secrets, signed download URLs or attachment keys. Avoid raw Matrix IDs in high-volume logs unless explicitly needed and appropriately protected. Set short operational log retention and restrict access. CloudFront access logging must not inadvertently record query-string access tokens. DynamoDB/S3/Secrets Manager encryption at rest protects infrastructure data but does not imply server access to plaintext E2EE contents.

### 13.3 Abuse, administration and user data

Closed registration is mandatory by default. Provide audited administrator commands for account creation, registration-token issuance, suspension/deactivation, session revocation, room/server blocking, quota adjustments, event reports, safe media removal, federation retry inspection and backup/restore. Enforce admin privileges independently of normal user tokens. Matrix room ACLs are protocol state; deployment-specific admission/abuse limits are local policy, not invented room auth rules. Unknown events must not become a bypass. Preserve protocol-required authorization graph during retention/deletion. E2EE prevents inspection of most message contents; report and moderation mechanisms must rely on metadata, explicit user reports and account controls without pretending the server can scan encrypted attachments.

## 14. Reliability, operations and observability

| Failure | Required recovery |
|---|---|
| Web environment killed during wait | Client retries with old token; another environment reconstructs response |
| AppSync disconnect/missed notification | Reconnect and wake; final timeout read retrieves committed data |
| Repeated/reordered hints | Harmless extra work, no duplicate state or cursor regression |
| Commit response lost / concurrent writer | Durable transaction result lookup, reload and conditional retry |
| Stream retry or retention expiry | Idempotent dispatch; indexed durable outbox recovery |
| Queue duplicate or DLQ | Conditional claim/fencing and durable ledger; replay safely |
| Remote server offline | Persist pending work, back off and resume; preserve key deliveries |
| Lost to-device HTTP response | Keep unacknowledged messages until valid subsequent token |
| Partial large room write/upload | Invisible staged objects; publish only completed manifest; reclaim safe orphans |
| Rolling deployment | Old/new revisions use compatible schemas and valid tokens |

Schedule a bounded maintenance Event Function initially every 15 minutes (tunable) for overdue pending outbox work, federation retries, orphan uploads/staging, expired UIA/auth records, eligible sync-log compaction and acknowledged inbox cleanup. Use due-work indexes and bounded pages, not full-table scans. Per-event expiry/retry schedules and normal streams deliver timely work; the sweeper is disaster recovery, not real-time database polling. Never apply TTL to unacknowledged key delivery, essential state/auth-chain records or unsent federation work. Sync history compaction must support old-token recovery with correct protocol behavior, not silently skip changes.

Enable DynamoDB PITR for critical state, versioned/retained S3 objects as appropriate, protected signing-key and token-secret backups, and tested restoration in an isolated environment. Restore data, media manifests, permanent server name, signing-key history and cursor metadata coherently. If point-in-time restoration invalidates cursors, use an explicit server epoch and correct resync/error semantics; do not issue silently regressed sequence positions. Document consistency boundaries between S3 and DynamoDB. Backups of ciphertext do not give operators client decryption keys.

Monitor actual AWS Web Function metrics [A12], especially environment CPU time, maximum memory, concurrency, request counts, duration, throttles and 5xx. Record custom bounded metrics: native allocator/cache bytes, active waiters, notifier connection and reconnects, sync response latency, DynamoDB reads/transaction conflicts, stream iterator age, oldest pending outbox/federation age, DLQ depth, device delivery backlog, media byte counts and rejected security requests. Use low-cardinality metrics (not one metric per room/user). Set alarms for abnormal memory, error rate, backlog, queue age and monthly spend. AWS Budgets alerts are not a hard spend cap; enforce runtime limits separately. Do not log every empty sync at info level if it increases cost unnecessarily.

## 15. Cost model and performance acceptance

### 15.1 Baseline workload and assumptions

Cost design scenario: five continuously connected devices, real HTTP long polling, 30-day month, one new text message/day, negligible media and small/private federation workload. Standard clients commonly use 30 s sync timeouts; honor actual client behavior. AppSync only has one connection per live server environment, not one per client. AWS may choose more environments; one is an illustrative measured-target scenario, not a guarantee. Real Matrix traffic also includes receipts, key changes, push, typing and device activity, so one message/day does not imply one durable write or notification/day.

Reference rates from AWS's US East (N. Virginia) examples, checked 2026-11-24 [A13,A14,A15]. Prices vary by region and can change; no free tier, taxes or credits assumed:

| Meter | Reference rate |
|---|---:|
| Web Function consumed memory | $0.0000036667 / GB-second |
| Web Function active CPU | $0.0000276944 / vCPU-second |
| Web Function requests | $0.30 / million |
| DynamoDB on-demand reads (example) | $0.125 / million read request units |
| AppSync Events connections | $0.08 / million connection-minutes |
| AppSync Events operations | $1.00 / million operations, including connection/subscription/ping and published/delivered messages |

Memory calculation for continuously running environments:

```text
T = 30 * 24 * 3600 = 2,592,000 s
memory_cost = sum over environments(integral of consumed_GB over time) * 0.0000036667
request_count ≈ 5 * T / 30 = 432,000 idle polls per month
request_cost = 432,000 * 0.30 / 1,000,000 = $0.1296
cpu_cost = actual vCPU-seconds * 0.0000276944
```

| Average consumed memory per continuously running environment | Monthly memory cost |
|---:|---:|
| 64 MiB | $0.59 |
| 128 MiB | $1.19 |
| 256 MiB | $2.38 |
| 512 MiB | $4.75 |
| 1 GiB | $9.50 |
| 2 GiB | $19.01 |

These are consumed memory estimates including V8/native/runtime overhead, not configured allocations. For five devices, assume one environment averaging 128 or 256 MiB, 3 ms active CPU/poll, four strongly consistent <=4 KiB read units per poll, and one live AppSync socket:

| Meter | Approx. monthly subtotal |
|---|---:|
| Memory (128 / 256 MiB) | $1.19 / $2.38 |
| Idle HTTP requests | $0.130 |
| Active sync CPU (1,296 vCPU-s) | $0.036 |
| Read units (1,728,000) | $0.216 |
| AppSync connection minutes (43,200) | $0.0035 |
| **Modeled idle application subtotal** | **$1.57 / $2.76** |

Actual read count/size, transaction reads/writes, E2EE device traffic, subscriber maintenance operations, Event Function invocations/duration, SQS and recovery scheduler, DynamoDB storage/PITR, S3, Secrets Manager/KMS, CloudFront/DNS, logging and data transfer are additional. Transactional reads/writes have different billing from ordinary reads/writes. One small message/day adds little to the modeled low-traffic application cost, but a busy federated room may dominate costs even with only five local devices. No claim of a fixed monthly total or measured Rust savings is made. The previous illustrative budget of $4–$10/month for a small private deployment is only a planning range, subject to measured overhead and selected infrastructure extras.

### 15.2 Performance measurement protocol

Measure the exact deployed artifact, not a standalone Rust process:

1. Measure startup, consumed-memory and CPU baseline for the addon/listener and AWS environment.
2. Measure idle with five concurrent 30-second polls for at least 24 hours; collect environment count/lifetimes, mean/peak memory, actual CPU and reads per poll, AppSync reconnects and operations.
3. Add one committed message per day and measure publish-to-sync latency across all live instances, including missed-notification timeout fallback. Include device-key updates and receipt traffic to represent real clients.
4. Stress concurrent polling, key claims, Argon2, attachments, inbound transactions and large state graphs; ensure memory guard and queue limits prevent OOM or starvation. Compare cache sizes and dependency changes before optimizing CPU.
5. Record actual AWS Cost and Usage/Billing data where available; do not equate process RSS or peak-memory metrics with integrated billed memory without checking the meter. Explain measurement limitations and regional pricing.

Target wake-up latency after a durable commit: p95 <= 2 s for a healthy subscription and small room, excluding external federation/network delay. With a missed hint, delivery must occur on the next bounded timeout/reconnect, not be lost. Memory target <= 256 MiB for five idle devices; stretch <= 128 MiB; CPU target <= 5 ms empty sync. These are engineering goals, not AWS SLAs or tested outcomes. Security and correctness take precedence.

## 16. Implementation plan and mandatory acceptance gates

Follow the sequence below. G0 is the infrastructure/runtime proof; do not build a large incompatible implementation first. Each stage must leave reproducible tests and a working, documented subset. Do not publish unrestricted federation until the security/protocol gates pass.

| Stage | Implementation | Exit gate |
|---|---|---|
| G0 — Platform proof | Rust native module, direct listener, real OpenTofu-managed deploy, OAC, AppSync fan-out, concurrency/streaming/memory | All §3.5 tests pass on real AWS; blockers documented |
| G1 — Persistence and sync | Auth/session basics, transactional global cursor/outbox, watch notifier, DynamoDB access, classic sync primitives | Race, duplicate, crash and pagination tests; no lost commits or skipped tokens |
| G2 — Local rooms | Ruma version-specific room engine, local membership/state/history, standard client login, room messaging | Local interop; correct room v12 creation/authorization and visibility; no false capability advertising |
| G3 — E2EE | Default encryption, device/public keys, atomic claims, to-device, cross-signing, backups and recovery | Real clients encrypt/decrypt/verify and recover; concurrent key claims and lost responses pass |
| G4 — Federation | Discovery, signing, graph ingestion, state resolution, joins, outgoing queues, remote E2EE | Cross-server Synapse tests and room-version conformance; offline retry and malicious graph tests |
| G5 — Media/mobile | S3 authenticated/federated media, native MSC4186, push, receipts, typing | Encrypted attachments both directions, Element X login/sync, background push, streaming limits |
| G6 — Production readiness | Full required endpoint audit, abuse controls, recovery, performance, cost, operations docs | Acceptance suite below, security review, backup restoration, measured bill and reproducible deploy |

### 16.1 Test suite requirements

Use Rust unit/property tests (`cargo test`, `proptest` where appropriate), fuzzing for untrusted canonical JSON/identifiers/graph ingestion, integration tests against local adapters and real DynamoDB, and Matrix ecosystem black-box tests. Integrate Complement, Complement Crypto and SyTest where applicable [T1–T3]. Pin known test revisions; retain reports with failures explicitly classified as missing features, unsupported optional scope or defects. No blanket skip of difficult security/E2EE/federation tests. Run `cargo fmt --check`, `cargo clippy`, dependency security review, and `tofu fmt/validate/plan` in CI. Test actual ARM64 native module and Lambda runtime in staging.

| Test | Required result |
|---|---|
| Standard clients | Element Web/Desktop and Element X Android/iOS login, initial and incremental sync without patches |
| Default E2EE | Newly created local DM/group is encrypted before invitations/message sends; client sends readable plaintext only locally, server stores ciphertext |
| Multiple devices | Device verification, public keys/cross-signing, key share and encrypted backup recovery succeed |
| Key claims | Parallel claims cannot consume same one-time key; fallback keys behave as specified |
| Lost key response | Unacknowledged to-device delivery survives dropped HTTP response/restart; subsequent valid token acknowledges only delivered keys |
| Federated rooms | Invite/join/leave/knock as applicable; both directions with Synapse; versions 6–12 pass before advertised |
| Federated E2EE | Both sides decrypt messages and attachments; remote device changes/key claims/direct-to-device exchange succeed |
| State conflicts | Official room-version state-resolution vectors; concurrent branching, missing auth, outlier/rejected/soft-fail cases correct |
| Authorization | Forged signature, unauthorized event/history, cross-device token, blocked server, invalid UIA and expired sessions rejected correctly |
| Media | Real client upload/download/thumbnail, encrypted bytes intact, authenticated remote multipart response, no unauthenticated exposure |
| Realtime | One AppSync publish wakes all live web environments; commit during initial read cannot be lost; duplicate/reordered/missing hints safe |
| Long polls | Five or more concurrent pending requests, concurrent sends/keys/federation still work; cancellations release permits; bounded timeouts |
| Durable order | Concurrent/failed transactions never create cursor gaps; truncation cannot advance over undelivered to-device or unrepresented changes |
| Federation retry | Remote downtime, duplicate transactions, ambiguous response, lease expiry and queue DLQ/replay do not lose work |
| Infrastructure | OpenTofu clean apply, stable second plan, import/drift behavior, immutable revision rollback, protected production data |
| Security | SSRF/DNS rebinding, overlarge JSON/media, malformed graph, origin bypass and resource limits tested |
| Recovery | Instance termination, stream failure, AppSync loss, DB conflict, rollback and isolated restore demonstrated |
| Cost | Actual memory/CPU/requests/DB/AppSync metrics measured against §15; unexpected cost explained |

### 16.2 Definition of done

- Deployable Rust native addon plus Rust worker artifacts; no production protocol logic in JS.
- Reproducible OpenTofu deployment from a clean target environment and documented secret bootstrap/first-user creation.
- Standard client and federation interoperability demonstrated with recorded versions and test results; honest advertised capabilities/room versions.
- E2EE enabled by default, encrypted media and key recovery demonstrated; no server-side message decryption.
- Real long polling across multiple Lambda environments with AppSync wake-up, durable cursor correctness and no continuous DB polling.
- Security review, backup/restore, operator runbooks, resource guards and measured costs delivered. Known incompatibilities explicitly listed.

## 17. Normative references and implementation sources

Use these sources rather than inventing AWS resource names, Matrix endpoint behaviors or cryptographic algorithms. Check pinned versions and provider schemas at implementation time. Links verified or selected as official documentation on the specification date; all prices and availability are time-sensitive.

### Matrix

- **[M1]** [Matrix v1.19 Client-Server API](https://spec.matrix.org/v1.19/client-server-api/) — complete endpoint index, auth, E2EE, sync, media and error semantics.
- **[M2]** [Matrix v1.19 Server-Server API](https://spec.matrix.org/v1.19/server-server-api/) — federation discovery, signatures, event ingestion, EDUs, key and media APIs.
- **[M3]** [Matrix v1.19 room versions](https://spec.matrix.org/v1.19/rooms/) — exact event format, authorization and state resolution per room version.
- **[M4]** [Matrix v1.19 appendices](https://spec.matrix.org/v1.19/appendices/) — canonical JSON, signing, identifiers and related primitives.
- **[M5]** [MSC4186: Simplified Sliding Sync](https://github.com/matrix-org/matrix-spec-proposals/pull/4186) and [Matrix 2.0 announcement](https://matrix.org/blog/2024/10/29/matrix-2.0-is-here/) — native Sliding Sync compatibility.
- **[M6]** [Matrix Push Gateway API](https://spec.matrix.org/v1.19/push-gateway-api/) — standard client push notifications.
- [Matrix spec source and API definitions](https://github.com/matrix-org/matrix-spec) — generate required endpoint inventory and pin source revision.

### Rust

- **[R1]** [Ruma state resolution documentation](https://docs.ruma.dev/ruma_state_res/) — supported room versions and library boundaries.
- [Ruma repository](https://github.com/ruma/ruma), [Ruma signatures](https://docs.ruma.dev/ruma_signatures/).
- [napi-rs](https://napi.rs/), [Node-API](https://nodejs.org/api/n-api.html), [Tokio watch](https://docs.rs/tokio/latest/tokio/sync/watch/), [Axum](https://docs.rs/axum/).
- [AWS SDK for Rust](https://docs.aws.amazon.com/sdk-for-rust/latest/dg/welcome.html), [Rust Lambda runtime](https://github.com/awslabs/aws-lambda-rust-runtime).

### AWS and OpenTofu

- **[A1]** [Lambda Web Functions](https://docs.aws.amazon.com/lambda/latest/dg/web-functions.html) — HTTP server model, usage-based billing, concurrent environments.
- **[A2]** [Web Function runtimes](https://docs.aws.amazon.com/lambda/latest/dg/web-functions-runtimes.html) — supported managed Node.js versions.
- **[A3]** [Building Web Functions with Node.js](https://docs.aws.amazon.com/lambda/latest/dg/web-functions-nodejs.html) — endpoint binding, startup deadline and memory constraints.
- **[A4]** [Web Function configuration](https://docs.aws.amazon.com/lambda/latest/dg/web-functions-configuration.html) and [Lambda quotas](https://docs.aws.amazon.com/lambda/latest/dg/gettingstarted-limits.html#lambda-web-functions-limits) — ARM64 native binaries, environment limits, endpoint configuration (see Web Functions section).
- **[A5]** [AppSync Events WebSocket protocol](https://docs.aws.amazon.com/appsync/latest/eventapi/event-api-websocket-protocol.html) — IAM subscription, keepalive and reconnection protocol.
- **[A6]** [AppSync HTTP publication](https://docs.aws.amazon.com/appsync/latest/eventapi/publish-http.html).
- **[A7]** [Create a Web Function](https://docs.aws.amazon.com/lambda/latest/dg/web-functions-create.html), [CreateWebFunction API](https://docs.aws.amazon.com/lambda/latest/lambda-web/API_CreateWebFunction.html) and [Web Function endpoints](https://docs.aws.amazon.com/lambda/latest/dg/web-functions-endpoints.html) — resource lifecycle.
- **[A8]** [Web Function revisions](https://docs.aws.amazon.com/lambda/latest/dg/web-functions-revisions.html) and [deployment patterns](https://docs.aws.amazon.com/lambda/latest/dg/web-functions-deployment.html) — immutable rollout/rollback.
- **[A9]** [DynamoDB transactions](https://docs.aws.amazon.com/amazondynamodb/latest/developerguide/transaction-apis.html) — atomicity, limits and idempotency; [DynamoDB Streams with Lambda](https://docs.aws.amazon.com/amazondynamodb/latest/developerguide/Streams.Lambda.html).
- **[A10]** [Web Function endpoint access control](https://docs.aws.amazon.com/lambda/latest/dg/web-functions-endpoint-access-control.html) and [CloudFront Web Function OAC](https://docs.aws.amazon.com/AmazonCloudFront/latest/DeveloperGuide/private-content-restricting-access-to-lambda-web.html) — preserve viewer Authorization, private origin and `always-amz-auth`.
- **[A11]** [Web Function permissions](https://docs.aws.amazon.com/lambda/latest/dg/web-functions-permissions.html) — execution and resource policies.
- **[A12]** [Web Function CloudWatch metrics](https://docs.aws.amazon.com/lambda/latest/dg/web-functions-monitoring-metrics.html) — measure CPU/memory/concurrency.
- **[A13]** [Lambda pricing](https://aws.amazon.com/lambda/pricing/) (Web Functions section, US East examples).
- **[A14]** [AppSync pricing](https://aws.amazon.com/appsync/pricing/) (Events section).
- **[A15]** [DynamoDB pricing](https://aws.amazon.com/dynamodb/pricing/on-demand/).
- [OpenTofu documentation](https://opentofu.org/docs/) and [OpenTofu registry](https://registry.opentofu.org/) — actual pinned provider schemas and backend requirements.

### Conformance testing

- **[T1]** [Complement](https://github.com/matrix-org/complement).
- **[T2]** [Complement Crypto](https://github.com/matrix-org/complement-crypto).
- **[T3]** [SyTest](https://github.com/matrix-org/sytest).

## 18. Explicit assumptions and unresolved validation

The runtime and infrastructure architecture is fixed. The specification is not a deployed proof or a declaration of Matrix compliance. The permanent domain, AWS region/account, final dependency versions and provider versions are deployment inputs. Private registration, single region, default v12 rooms, remote unencrypted-room policy, room versions 6–12, five-device cost scenario and initial numeric limits are engineering choices described above. Versions 1–5 are explicitly outside the initial federation compatibility baseline because the chosen Ruma crate does not guarantee their state-resolution semantics. Broader room-version support must not be advertised until separately implemented and tested.

The two highest-priority unresolved deployment risks are the Rust-owned native listener's operation inside the managed Node.js Web Function lifecycle, and sufficient OpenTofu resource coverage for the new AWS APIs. Both are G0 blockers, not reasons to substitute another design. Actual consumed memory, media streaming limits, federation edge signature preservation, and current client interoperability must also be established empirically. The implementation agent must report any failed gate, with evidence, before declaring the corresponding feature complete.

**End of specification.**
