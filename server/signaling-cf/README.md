# FastDesk Signaling (Cloudflare Worker + Durable Object)

Minimal WebSocket signaling relay using Cloudflare Workers Free tier and Durable Objects with WebSocket Hibernation.

- **Minimal persistent state:** The Durable Object stores **only** rate-limit counters (`failedAttempts`), lock status (`locked`), and `pairingCreatedAt` timestamp in `ctx.storage` to survive eviction/hibernation. It **never** stores SDP, ICE candidates, plaintext pairing codes, or message contents.
- **Automatic cleanup:** When a room locks (5 failed attempts) or expires (120s TTL), `ctx.storage.setAlarm` schedules automatic `deleteAll()` cleanup.
- **Abuse limits:** Enforces max 2 sockets per room (1 host + 1 client) and max 16 KB per WebSocket message.

## Local Test & Deploy

```powershell
cd server/signaling-cf
npm install
npx tsc --noEmit

# Local test
npx wrangler dev

# Deploy to Cloudflare Workers
npx wrangler deploy
```

After deploying, copy your `wss://<worker-subdomain>.workers.dev/ws` URL into `config.local.toml` (never commit `config.local.toml`).
