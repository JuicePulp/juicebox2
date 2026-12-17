# Upload tuning

Where the bottleneck lives for browser uploads, and what is actually worth tuning.
Measurements come from the shaped-link harness in `scripts/shaped-upload-test.mjs`
and `scripts/shaped-cf-upload-test.mjs` (real upload engine, fake TUS origin,
token-bucket bandwidth, injected RTT, optional fake Cloudflare edge).

## The short version

- Below ~20 Mbps the link is the bottleneck: the client already reaches
  96-99% of the link on shaped 1 Mbps / 300 ms links.
- High RTT with small files is the weak spot (4 MiB at 250 ms RTT measured
  56-61%): the loss is fixed round-trip overhead (session create, chunk acks,
  finalize), not chunk sizing. More parts (smaller `TUS_MIN_PART`) gives more
  parallel streams and steadier results.
- For uploads the origin is the receiver, so origin congestion control (BBR)
  does almost nothing. The receive window is what matters.

## HTTP/3

juiceback and juicehost start a QUIC/HTTP3 listener on `quic_port` (default:
the HTTP port + 1) when built with the `quic` feature (the default), and the
TCP listener advertises it:

```
Alt-Svc: h3=":<quic_port>"; ma=86400
```

Alt-Svc is already emitted; there is nothing to configure for discovery. A
browser caches the hint for `ma` seconds (one day here) and then tries h3 for
later requests.

Deployment checklist:

- [ ] **Trusted certificate for the QUIC listener.** The listener currently
  uses a self-signed rcgen certificate (generated at startup, or loaded from
  `quic_cert_path`). Browsers reject it, so h3 silently falls back to h2. Put a
  certificate your clients trust at `quic_cert_path` before expecting any h3
  traffic.
- [ ] **UDP reachable.** Open `quic_port/udp` in every firewall and security
  group between client and origin; HTTP only needs TCP.
- [ ] **Flow-control headroom.** The h3 listener defaults to 64 concurrent
  bidirectional streams, a 16 MiB stream receive window and a 64 MiB connection
  receive window (16 MiB send window), so a 64-part upload does not stall at one
  window per RTT on a 100+ ms link. Tune them with
  `juiceutils::server::QuicTransportLimits`; zero values fall back to the
  defaults and windows are clamped to 1 GiB.

### A/B HTTP/2 vs HTTP/3

Split by user population, not by request:

- Keep a control cohort on h2 by not advertising Alt-Svc to it (use a short
  `ma` during the experiment, or a separate hostname/edge): Alt-Svc sticks in
  the browser cache for `ma` seconds.
- Record per upload, not per request: time-to-complete (p50/p95), retry count,
  bytes retransmitted, completion rate, and throughput as a share of the shaped
  link on lossy profiles (`scripts/shaped-upload-test.mjs` shapes bandwidth and
  RTT).
- Expect h3 to win on lossy, mobile and high-RTT links and to possibly lose on
  fast, low-loss links. Roll out per population and keep h2 as the fallback.

## Deployment checklist

### Origin sysctls (juiceback / juicehost / storage host)

The receive window is the lever that matters for uploads; 64 MiB matches the
h3 connection receive window default.

```
# /etc/sysctl.d/99-juicebox-upload.conf
# Receive side (uploads: the origin is the receiver)
net.core.rmem_max = 67108864
net.ipv4.tcp_rmem = 4096 131072 67108864

# Send side (only matters if the origin also serves large downloads)
net.core.wmem_max = 67108864
net.ipv4.tcp_wmem = 4096 131072 67108864
net.ipv4.tcp_mtu_probing = 1
```

Apply with `sysctl --system`.

### Caddy (edge -> origin)

```
f.juicey.dev {
    reverse_proxy 127.0.0.1:6401 {
        transport http {
            versions 2
        }
    }
}
```

- `versions 2` speaks h2c (HTTP/2 cleartext, prior knowledge) upstream; both
  juiceback and juicehost serve it, so many parallel TUS PATCHes multiplex over
  one connection instead of opening one per part.
- Do not set `request_buffers` (or `response_buffers`): that buffers whole
  upload bodies at the edge.
- Leave proxy timeouts unset (or generous) for upload routes.

### Cloudflare

- **HTTP/3**: per-zone toggle. It only affects the client<->edge hop; A/B it as
  above.
- **Maximum Upload Size**: 100 MB (Free/Pro), 200 MB (Business), up to 5 GB
  (Enterprise). Keep parts well under the cap (juicebox uses 96 MiB max).
- **Proxy read timeout**: 125 s (error 524). A single PATCH must finish well
  inside it; the client targets ~3-60 s of airtime per chunk.
- **Argo Smart Routing**: optimizes the edge->origin leg; the only edge lever
  that touches the origin path.

### What not to expect

- **0-RTT does not cover POST/PATCH.** Resumption cannot speed up uploads.
- **QUIC can be slower than TCP on fast links.** Measure instead of assuming.
- **BBR does not help uploads.** The origin is the receiver and never picks the
  congestion-control algorithm; BBR helps the download direction.

## Server-side concurrency

- `juicehost` `[limits] max_concurrent_uploads` defaults to 96 (64 parallel
  TUS parts plus concat and headroom).
- `juicehost` `[threads] worker_threads` defaults to the machine's available
  parallelism (clamped 2-32).
- `juiceback` DB pool defaults to 16; TUS request governor is 4096/min per IP.
- QUIC windows are per connection: at 256 connections and a 64 MiB receive
  window the worst case is 16 GiB of receive buffering. Lower `max_connections`
  (or the window) on memory-constrained hosts.

## Client chunk guidance

- Slow/mobile links: the 256 KiB floor is deliberate; keep it.
- Fast, reliable links: larger chunks (up to ~50 MiB, or ~60 s of airtime)
  reduce request overhead, but must stay under the edge body cap and the
  125 s proxy timeout.
- Parallelism comes from TUS partial uploads + concat (the protocol-legal
  way), not concurrent PATCHes on one upload resource.
