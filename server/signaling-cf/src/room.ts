import { DurableObject } from "cloudflare:workers";
import type { Env } from "./index";

const PAIRING_TTL_MS = 120_000;
const MAX_PAIRING_ATTEMPTS = 5;
const MAX_MESSAGE_BYTES = 16 * 1024;
const MAX_SOCKETS_PER_ROOM = 2;
const MAX_PROBE_SOCKETS = 8;
// Keep lock state for 5 minutes after lock/expiry before alarm wipes storage.
const LOCK_CLEANUP_DELAY_MS = 5 * 60_000;

const KEY_PAIRING_CREATED_AT = "pairingCreatedAt";
const KEY_FAILED_ATTEMPTS = "failedAttempts";
const KEY_LOCKED = "locked";

interface SignalingEnvelope {
  type: string;
  [key: string]: unknown;
}

export class SignalingRoom extends DurableObject {
  private pairingCreatedAt: number | null = null;
  private failedAttempts = 0;
  private locked = false;

  constructor(ctx: DurableObjectState, env: Env) {
    super(ctx, env);
    this.ctx.blockConcurrencyWhile(async () => {
      const [createdAt, attempts, locked] = await Promise.all([
        this.ctx.storage.get<number>(KEY_PAIRING_CREATED_AT),
        this.ctx.storage.get<number>(KEY_FAILED_ATTEMPTS),
        this.ctx.storage.get<boolean>(KEY_LOCKED),
      ]);
      this.pairingCreatedAt = createdAt ?? null;
      this.failedAttempts = attempts ?? 0;
      this.locked = locked ?? false;
    });
  }

  async fetch(request: Request): Promise<Response> {
    const url = new URL(request.url);
    const role = url.searchParams.get("role");
    if (role !== "host" && role !== "client" && role !== "probe") {
      return new Response("Invalid role", { status: 400 });
    }

    if (this.locked) {
      return new Response("Room locked", { status: 403 });
    }

    if (role === "probe") {
      if (this.ctx.getWebSockets("probe").length >= MAX_PROBE_SOCKETS) {
        return new Response("Too many probes", { status: 429 });
      }
      const pair = new WebSocketPair();
      const [client, server] = Object.values(pair);
      // Accept probe socket without touching or kicking active host/client sockets.
      this.ctx.acceptWebSocket(server, ["probe"]);
      return new Response(null, { status: 101, webSocket: client });
    }

    // Close any previous socket with the same session role so at most 1 host + 1 client exist.
    for (const existing of this.ctx.getWebSockets(role)) {
      try {
        existing.close(1000, "Replaced by newer connection");
      } catch {
        // Ignore already closed socket
      }
    }

    const otherRole = role === "host" ? "client" : "host";
    const activeTotal = this.ctx.getWebSockets(otherRole).length + 1;
    if (activeTotal > MAX_SOCKETS_PER_ROOM) {
      return new Response("Room full", { status: 429 });
    }

    const pair = new WebSocketPair();
    const [client, server] = Object.values(pair);

    this.ctx.acceptWebSocket(server, [role]);

    if (role === "host") {
      this.pairingCreatedAt = Date.now();
      this.failedAttempts = 0;
      this.locked = false;
      await this.persistState();
    }

    return new Response(null, { status: 101, webSocket: client });
  }

  async webSocketMessage(ws: WebSocket, message: string | ArrayBuffer): Promise<void> {
    const byteLen =
      typeof message === "string"
        ? new TextEncoder().encode(message).byteLength
        : message.byteLength;
    if (byteLen > MAX_MESSAGE_BYTES) {
      this.sendJson(ws, { type: "Error", message: "Message exceeds 16 KB limit" });
      try {
        ws.close(1009, "Message too large");
      } catch {
        // Ignore
      }
      return;
    }

    if (typeof message !== "string") {
      return;
    }

    let parsed: SignalingEnvelope;
    try {
      parsed = JSON.parse(message) as SignalingEnvelope;
    } catch {
      this.sendJson(ws, { type: "Error", message: "Invalid JSON" });
      return;
    }

    const tags = this.ctx.getTags(ws);
    const senderRole = tags[0];
    const targetRole = senderRole === "host" ? "client" : "host";

    if (this.locked) {
      this.sendJson(ws, { type: "Error", message: "Room locked" });
      try {
        ws.close(1008, "Room locked");
      } catch {
        // Ignore
      }
      return;
    }

    if (senderRole === "probe") {
      // Probe sockets may ONLY forward fastdesk-probe requests to Host.
      if (
        parsed.type === "IceCandidate" &&
        typeof parsed.candidate === "string" &&
        parsed.candidate.startsWith("fastdesk-probe:")
      ) {
        this.forwardToRole("host", message);
      }
      return;
    }

    if (parsed.type === "PairRequest" && senderRole === "client") {
      const hasAuthToken =
        typeof parsed.auth_token === "string" && parsed.auth_token.trim().length > 0;
      const now = Date.now();
      if (
        !hasAuthToken &&
        this.pairingCreatedAt !== null &&
        now - this.pairingCreatedAt > PAIRING_TTL_MS
      ) {
        this.sendJson(ws, {
          type: "PairResult",
          accepted: false,
          reason: "Pairing code expired (TTL 120s)",
          issued_token: "",
          host_pubkey_hex: "",
        });
        return;
      }
    }

    if (parsed.type === "PairResult" && senderRole === "host") {
      const accepted = Boolean(parsed.accepted);
      if (!accepted) {
        this.failedAttempts += 1;
        await this.ctx.storage.put(KEY_FAILED_ATTEMPTS, this.failedAttempts);
        if (this.failedAttempts >= MAX_PAIRING_ATTEMPTS) {
          this.forwardToRole(targetRole, message);
          await this.lockAndClose("Too many failed pairing attempts");
          return;
        }
      } else {
        this.failedAttempts = 0;
        await this.ctx.storage.put(KEY_FAILED_ATTEMPTS, 0);
      }
    }

    if (parsed.type === "RegisterHost" && senderRole === "host") {
      this.pairingCreatedAt = Date.now();
      this.failedAttempts = 0;
      this.locked = false;
      await this.persistState();
      return;
    }

    if (
      senderRole === "host" &&
      parsed.type === "IceCandidate" &&
      typeof parsed.candidate === "string" &&
      parsed.candidate.startsWith("fastdesk-pong:")
    ) {
      this.forwardToRole("probe", message);
    }

    this.forwardToRole(targetRole, message);
  }

  async webSocketClose(_ws: WebSocket, _code: number, _reason: string, _wasClean: boolean): Promise<void> {
    // Only counters/lock state are stored; cleaned up via alarm when locked/expired.
  }

  async webSocketError(ws: WebSocket, _error: unknown): Promise<void> {
    try {
      ws.close(1011, "WebSocket error");
    } catch {
      // Ignore
    }
  }

  async alarm(): Promise<void> {
    await this.ctx.storage.deleteAll();
    this.pairingCreatedAt = null;
    this.failedAttempts = 0;
    this.locked = false;
  }

  private async persistState(): Promise<void> {
    await this.ctx.storage.put({
      [KEY_PAIRING_CREATED_AT]: this.pairingCreatedAt,
      [KEY_FAILED_ATTEMPTS]: this.failedAttempts,
      [KEY_LOCKED]: this.locked,
    });
  }

  private forwardToRole(role: string, raw: string): void {
    for (const peer of this.ctx.getWebSockets(role)) {
      try {
        peer.send(raw);
      } catch {
        // Ignore broken peer socket
      }
    }
  }

  private sendJson(ws: WebSocket, payload: unknown): void {
    try {
      ws.send(JSON.stringify(payload));
    } catch {
      // Ignore
    }
  }

  private async lockAndClose(reason: string): Promise<void> {
    this.locked = true;
    await this.persistState();
    await this.ctx.storage.setAlarm(Date.now() + LOCK_CLEANUP_DELAY_MS);
    for (const sock of this.ctx.getWebSockets()) {
      this.sendJson(sock, { type: "Error", message: reason });
      try {
        sock.close(1008, reason);
      } catch {
        // Ignore
      }
    }
  }
}
