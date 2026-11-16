// Radiance Flow live lines for browsers (owner, 2026-11-16: "replace SSE with real websocket / grpc / protobuf").
// One WebSocket to /ws with binary protobuf frames (live.proto). A screen subscribes with its Live_hub ticket and
// the last offset it saw; a dropped line reconnects with backoff and resumes by offset. After repeated failures the
// screen falls back to a 15 s JSON poll until the socket works again. No SSE.
import { create, fromBinary, toBinary } from "@bufbuild/protobuf";
import {
  ClientFrameSchema,
  ServerFrameSchema,
  type ServerFrame,
} from "./gen/radiance/flow/v1/live_pb.js";

export interface LiveMessage {
  /** The event's offset (the shop's rpos_events.event_id for pos.live). */
  id: number;
  type: string;
  /** The payload, already JSON-parsed. */
  data: unknown;
  at: number;
}

export interface LiveOptions {
  /** wss://live.radianceph.com:8443/ws */
  url: string;
  /** Returns a fresh ticket (POS v3: live/ticket). Called on connect and after a 401. */
  ticket: () => Promise<string>;
  topic?: string;
  /** Resume after this offset (0: only new events). Kept up to date as events arrive. */
  after?: number;
  onEvent: (m: LiveMessage) => void;
  /** "ws" | "poll" | "down": for a small status dot. */
  onState?: (s: "ws" | "poll" | "down") => void;
  /** The JSON poll fallback: GET <pollUrl>?t=<ticket>&after=<offset> → {events:[{id,type,data}]} */
  pollUrl?: string;
  pollEveryMs?: number;
}

const decoder = new TextDecoder();

export class LiveLine {
  private ws: WebSocket | null = null;
  private after: number;
  private tries = 0;
  private stopped = false;
  private pingTimer: ReturnType<typeof setInterval> | null = null;
  private pollTimer: ReturnType<typeof setTimeout> | null = null;
  private retryTimer: ReturnType<typeof setTimeout> | null = null;

  constructor(private readonly o: LiveOptions) {
    this.after = o.after ?? 0;
  }

  start(): void {
    this.stopped = false;
    void this.open();
  }

  stop(): void {
    this.stopped = true;
    this.clearTimers();
    this.ws?.close();
    this.ws = null;
  }

  /** The last offset seen (to resume after a page reload). */
  get offset(): number {
    return this.after;
  }

  private clearTimers(): void {
    if (this.pingTimer) clearInterval(this.pingTimer);
    if (this.pollTimer) clearTimeout(this.pollTimer);
    if (this.retryTimer) clearTimeout(this.retryTimer);
    this.pingTimer = this.pollTimer = this.retryTimer = null;
  }

  private send(frame: Parameters<typeof create<typeof ClientFrameSchema>>[1]): void {
    if (this.ws?.readyState === WebSocket.OPEN) {
      this.ws.send(toBinary(ClientFrameSchema, create(ClientFrameSchema, frame)));
    }
  }

  private async open(): Promise<void> {
    if (this.stopped) return;
    let ticket: string;
    try {
      ticket = await this.o.ticket();
    } catch {
      return this.retry();
    }
    const ws = new WebSocket(this.o.url);
    ws.binaryType = "arraybuffer";
    this.ws = ws;
    ws.onopen = () => {
      this.send({
        frame: {
          case: "subscribe",
          value: { id: "line", ticket, topic: this.o.topic ?? "pos.live", key: "", after: BigInt(this.after) },
        },
      });
      this.pingTimer = setInterval(() => this.send({ frame: { case: "ping", value: { at: BigInt(Date.now()) } } }), 25_000);
    };
    ws.onmessage = (ev) => {
      if (!(ev.data instanceof ArrayBuffer)) return;
      let f: ServerFrame;
      try {
        f = fromBinary(ServerFrameSchema, new Uint8Array(ev.data));
      } catch {
        return;
      }
      this.onFrame(f);
    };
    ws.onclose = () => {
      if (this.pingTimer) clearInterval(this.pingTimer);
      this.pingTimer = null;
      if (this.ws === ws) this.ws = null;
      this.retry();
    };
    ws.onerror = () => ws.close();
  }

  private onFrame(f: ServerFrame): void {
    switch (f.frame.case) {
      case "hello":
        if (f.frame.value.subscribed) {
          this.tries = 0;
          if (this.pollTimer) clearTimeout(this.pollTimer);
          this.pollTimer = null;
          this.o.onState?.("ws");
        }
        return;
      case "event": {
        const e = f.frame.value.event;
        if (!e) return;
        const id = Number(e.offset);
        if (id <= this.after) return;
        this.after = id;
        let data: unknown = {};
        try {
          data = JSON.parse(decoder.decode(e.payload));
        } catch {
          /* a broken payload arrives as {} (as the old SSE line did) */
        }
        this.o.onEvent({ id, type: e.type, data, at: Number(e.at) });
        return;
      }
      case "error":
        // 401: the ticket expired; the next connect asks for a new one
        this.ws?.close();
        return;
      default:
        return;
    }
  }

  private retry(): void {
    if (this.stopped) return;
    this.tries += 1;
    const wait = Math.min(30_000, 1000 * 2 ** Math.min(this.tries, 5)) * (0.75 + Math.random() * 0.5);
    if (this.tries >= 3 && this.o.pollUrl) {
      this.o.onState?.("poll");
      if (!this.pollTimer) void this.poll();
    } else if (this.tries >= 3) {
      this.o.onState?.("down");
    }
    this.retryTimer = setTimeout(() => void this.open(), wait);
  }

  /** The fallback while the socket is down: one JSON request every 15 s. */
  private async poll(): Promise<void> {
    if (this.stopped || !this.o.pollUrl || this.ws?.readyState === WebSocket.OPEN) return;
    try {
      const t = await this.o.ticket();
      const sep = this.o.pollUrl.includes("?") ? "&" : "?";
      const r = await fetch(`${this.o.pollUrl}${sep}t=${encodeURIComponent(t)}&after=${this.after}`, { credentials: "same-origin" });
      if (r.ok) {
        const body = (await r.json()) as { events?: { id: number; type: string; data: unknown }[] };
        for (const e of body.events ?? []) {
          if (e.id > this.after) {
            this.after = e.id;
            this.o.onEvent({ id: e.id, type: e.type, data: e.data, at: Date.now() });
          }
        }
      }
    } catch {
      /* try again next round */
    }
    this.pollTimer = setTimeout(() => void this.poll(), this.o.pollEveryMs ?? 15_000);
  }
}

// the frames themselves, for tests and tools
export { ClientFrameSchema, ServerFrameSchema, create, fromBinary, toBinary };

export function connect(o: LiveOptions): LiveLine {
  const l = new LiveLine(o);
  l.start();
  return l;
}
