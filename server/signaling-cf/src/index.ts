import { SignalingRoom } from "./room";

export { SignalingRoom };

export interface Env {
  SIGNALING_ROOM: DurableObjectNamespace<SignalingRoom>;
}

export default {
  async fetch(request: Request, env: Env): Promise<Response> {
    const url = new URL(request.url);

    if (url.pathname === "/health") {
      return new Response("ok", { status: 200 });
    }

    if (url.pathname !== "/ws") {
      return new Response("Not Found", { status: 404 });
    }

    if (request.headers.get("Upgrade")?.toLowerCase() !== "websocket") {
      return new Response("Expected WebSocket upgrade", { status: 426 });
    }

    const roomId = url.searchParams.get("room")?.trim();
    const role = url.searchParams.get("role")?.trim();
    if (!roomId || roomId.length > 64 || (role !== "host" && role !== "client" && role !== "probe")) {
      return new Response("Invalid room or role", { status: 400 });
    }

    const id = env.SIGNALING_ROOM.idFromName(roomId);
    const stub = env.SIGNALING_ROOM.get(id);
    return stub.fetch(request);
  },
};
