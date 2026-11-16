// The generated frames round-trip, and their bytes are what the Rust server (prost) decodes.
import { test } from "node:test";
import assert from "node:assert/strict";
import { ClientFrameSchema, ServerFrameSchema, create, toBinary, fromBinary } from "../dist/flow-live.mjs";

test("subscribe frame bytes", () => {
  const f = create(ClientFrameSchema, { frame: { case: "subscribe", value: { id: "line", ticket: "t", topic: "pos.live", key: "", after: 5n } } });
  const b = toBinary(ClientFrameSchema, f);
  // field 1 (subscribe), length-delimited; inside: 1:"line" 2:"t" 3:"pos.live" 5:5
  assert.deepEqual(Array.from(b), [10, 21, 10, 4, 108, 105, 110, 101, 18, 1, 116, 26, 8, 112, 111, 115, 46, 108, 105, 118, 101, 40, 5]);
  const back = fromBinary(ClientFrameSchema, b);
  assert.equal(back.frame.case, "subscribe");
});

test("event frame decodes", () => {
  const f = create(ServerFrameSchema, { frame: { case: "event", value: { sub: "line", event: { topic: "pos.live", offset: 7n, type: "notice", payload: new TextEncoder().encode('{"a":1}') } } } });
  const back = fromBinary(ServerFrameSchema, toBinary(ServerFrameSchema, f));
  assert.equal(back.frame.case, "event");
  assert.equal(back.frame.value.event.offset, 7n);
});
