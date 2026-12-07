// Replicord over a Cloudflare Worker.
//
// The Worker terminates the client's WebSocket and opens a TCP connection to a
// Replicord listener. Bytes are copied unchanged in both directions; Replicord's
// own length-prefixed framing survives arbitrary chunk boundaries.
//
// Deploy:
//   wrangler secret put REPLICORD_TOKEN       # optional bearer token
//   wrangler deploy
//
// Client side:
//   wss://<worker-host>/replicord, max_frame_bytes <= 1 MiB (see docs).

import { connect } from "cloudflare:sockets";

const MAX_BUFFERED = 4 * 1024 * 1024;

export default {
  async fetch(request, env, ctx) {
    const url = new URL(request.url);
    if (url.pathname !== "/replicord") {
      return new Response("not found", { status: 404 });
    }
    if ((request.headers.get("Upgrade") || "").toLowerCase() !== "websocket") {
      return new Response("expected a websocket upgrade", { status: 426 });
    }
    const protocols = (request.headers.get("Sec-WebSocket-Protocol") || "")
      .split(",")
      .map((value) => value.trim())
      .filter(Boolean);
    if (!protocols.includes("replicord/1")) {
      return new Response("expected the replicord/1 subprotocol", { status: 400 });
    }
    if (env.REPLICORD_TOKEN) {
      const expected = `Bearer ${env.REPLICORD_TOKEN}`;
      const presented = request.headers.get("Authorization") || "";
      if (presented !== expected) {
        return new Response("unauthorized", { status: 401 });
      }
    }
    if (!env.ORIGIN_HOST) {
      return new Response("ORIGIN_HOST is not configured", { status: 500 });
    }

    const [client, server] = Object.values(new WebSocketPair());
    server.accept();

    const socket = connect(
      {
        hostname: env.ORIGIN_HOST,
        port: Number(env.ORIGIN_PORT || 443),
      },
      { secureTransport: env.ORIGIN_TLS === "false" ? "off" : "on" },
    );

    const writer = socket.writable.getWriter();
    server.addEventListener("message", (event) => {
      if (typeof event.data === "string") {
        server.close(1003, "binary frames only");
        return;
      }
      writer.write(new Uint8Array(event.data)).catch(() => {
        server.close(1011, "upstream write failed");
      });
    });
    server.addEventListener("close", () => {
      writer.close().catch(() => {});
      socket.close().catch(() => {});
    });

    ctx.waitUntil(
      (async () => {
        const reader = socket.readable.getReader();
        try {
          for (;;) {
            const { done, value } = await reader.read();
            if (done) break;
            if (server.readyState !== WebSocket.OPEN) break;
            server.send(value);
            while (server.bufferedAmount > MAX_BUFFERED) {
              await new Promise((resolve) => setTimeout(resolve, 5));
            }
          }
        } catch {
          // The peer went away; the close below tells the client.
        } finally {
          try {
            server.close(1011, "upstream closed");
          } catch {
            // Already closed.
          }
          socket.close().catch(() => {});
        }
      })(),
    );

    return new Response(null, {
      status: 101,
      webSocket: client,
      headers: { "Sec-WebSocket-Protocol": "replicord/1" },
    });
  },
};
