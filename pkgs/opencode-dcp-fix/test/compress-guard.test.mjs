import assert from "node:assert/strict"
import test from "node:test"

import {
  activeCompressedBlocks,
  assertCompressRangeAllowed,
  dcpStatePath,
  parseBoundaryId,
} from "../lib/compress-guard.js"

const active = [
  {
    blockId: 1,
    startId: "@1@",
    endId: "@99@",
    startIndex: 1,
    endIndex: 99,
  },
]

function range(startId, endId) {
  return { topic: "phase", content: [{ startId, endId, summary: "summary" }] }
}

test("parses compact and XML message and block refs", () => {
  assert.deepEqual(parseBoundaryId("@12@"), { kind: "message", index: 12 })
  assert.deepEqual(parseBoundaryId("m0012"), { kind: "message", index: 12 })
  assert.deepEqual(parseBoundaryId("@b3@"), { kind: "block", blockId: 3 })
  assert.deepEqual(parseBoundaryId("b3"), { kind: "block", blockId: 3 })
  assert.equal(parseBoundaryId("not-an-id"), null)
})

test("rejects a block ID as start or end", () => {
  assert.throws(() => assertCompressRangeAllowed(range("@b1@", "@120@"), []), /compressed block/)
  assert.throws(() => assertCompressRangeAllowed(range("@100@", "@b1@"), []), /compressed block/)
})

test("rejects a raw range that overlaps an active block", () => {
  assert.throws(() => assertCompressRangeAllowed(range("@1@", "@150@"), active), /overlaps active compressed block/)
  assert.throws(() => assertCompressRangeAllowed(range("@50@", "@150@"), active), /overlaps active compressed block/)
  assert.throws(() => assertCompressRangeAllowed(range("@1@", "@99@"), active), /overlaps active compressed block/)
})

test("allows a raw range strictly after the active block", () => {
  assert.doesNotThrow(() => assertCompressRangeAllowed(range("@100@", "@180@"), active))
})

test("allows a raw range strictly before the active block", () => {
  const laterActive = [
    { blockId: 2, startId: "@200@", endId: "@250@", startIndex: 200, endIndex: 250 },
  ]
  assert.doesNotThrow(() => assertCompressRangeAllowed(range("@1@", "@199@"), laterActive))
})

test("accepts JSON string input from a tool call", () => {
  assert.throws(
    () => assertCompressRangeAllowed(JSON.stringify(range("@1@", "@150@")), active),
    /overlaps active compressed block/,
  )
})

test("ignores inactive blocks when loading state", async () => {
  const state = {
    prune: {
      messages: {
        blocksById: {
          1: { blockId: 1, active: false, startId: "@1@", endId: "@99@" },
          2: { blockId: 2, active: true, startId: "@100@", endId: "@150@" },
        },
      },
    },
  }
  const blocks = await activeCompressedBlocks("ses_test", {
    env: { XDG_DATA_HOME: "/tmp/fake-data" },
    readFile: async () => JSON.stringify(state),
  })
  assert.equal(blocks.length, 1)
  assert.equal(blocks[0].blockId, 2)
  assert.equal(blocks[0].startIndex, 100)
  assert.equal(blocks[0].endIndex, 150)
})

test("returns no blocks for a missing state file", async () => {
  const blocks = await activeCompressedBlocks("ses_test", {
    readFile: async () => {
      const error = new Error("missing")
      error.code = "ENOENT"
      throw error
    },
  })
  assert.deepEqual(blocks, [])
})

test("builds the DCP state path under XDG_DATA_HOME", () => {
  assert.equal(dcpStatePath("ses_abc", { XDG_DATA_HOME: "/tmp/data" }), "/tmp/data/opencode/storage/plugin/dcp/ses_abc.json")
})
