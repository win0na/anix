/**
 * Reject DCP range compressions that would fold an existing compressed block.
 *
 * DCP can nest summaries: a new range may start at a block ID or span the raw
 * messages covered by an active block, in which case DCP expands the old
 * summary into the new one. Long sessions do not want that stack. This guard
 * reads the persisted DCP state and fails the tool call before it can nest.
 */

import { readFile } from "node:fs/promises"
import { homedir } from "node:os"
import { join } from "node:path"

const COMPACT_MESSAGE = /^@([1-9]\d*)@$/
const COMPACT_BLOCK = /^@b([1-9]\d*)@$/i
const XML_MESSAGE = /^m(\d{4})$/
const XML_BLOCK = /^b([1-9]\d*)$/i
const SESSION_ID = /^[A-Za-z0-9._-]+$/

/**
 * Parse a DCP message or block reference in either id format.
 *
 * @param {unknown} value
 * @returns {{ kind: "message", index: number } | { kind: "block", blockId: number } | null}
 */
export function parseBoundaryId(value) {
  if (typeof value !== "string") return null
  const id = value.trim().toLowerCase()
  let match = id.match(COMPACT_MESSAGE) ?? id.match(XML_MESSAGE)
  if (match) return { kind: "message", index: Number.parseInt(match[1], 10) }
  match = id.match(COMPACT_BLOCK) ?? id.match(XML_BLOCK)
  if (match) return { kind: "block", blockId: Number.parseInt(match[1], 10) }
  return null
}

/**
 * @param {string} sessionID
 * @param {NodeJS.ProcessEnv} [env]
 */
export function dcpStatePath(sessionID, env = process.env) {
  const base = env.XDG_DATA_HOME || join(homedir(), ".local", "share")
  return join(base, "opencode", "storage", "plugin", "dcp", `${sessionID}.json`)
}

/**
 * @param {any} input
 * @returns {any}
 */
function normalizeInput(input) {
  if (typeof input !== "string") return input
  try {
    return JSON.parse(input)
  } catch {
    return input
  }
}

/**
 * Validate a DCP range-compress call against the active blocks.
 *
 * @param {unknown} rawInput
 * @param {{ blockId: number, startId?: string, endId?: string, startIndex: number | null, endIndex: number | null }[]} activeBlocks
 */
export function assertCompressRangeAllowed(rawInput, activeBlocks) {
  const input = normalizeInput(rawInput)
  if (!input || typeof input !== "object" || !Array.isArray(input.content)) return

  for (let position = 0; position < input.content.length; position++) {
    const entry = input.content[position]
    if (!entry || typeof entry !== "object") continue
    const start = parseBoundaryId(entry.startId)
    const end = parseBoundaryId(entry.endId)
    if (start?.kind === "block" || end?.kind === "block") {
      throw new Error(
        "compress range rejected: cannot use an existing compressed block as a boundary. " +
          "Select raw messages after the last active block instead.",
      )
    }
    if (start?.kind !== "message" || end?.kind !== "message") continue

    for (const block of activeBlocks) {
      if (block.startIndex === null || block.endIndex === null) continue
      const overlaps = start.index <= block.endIndex && end.index >= block.startIndex
      if (!overlaps) continue
      throw new Error(
        `compress range rejected: ${entry.startId}..${entry.endId} overlaps active compressed block ` +
          `@b${block.blockId}@ (${block.startId}..${block.endId}). Start after ${block.endId} and ` +
          "leave existing summaries intact.",
      )
    }
  }
}

/**
 * Read the active compressed blocks from DCP's persisted session state.
 *
 * @param {string} sessionID
 * @param {{ env?: NodeJS.ProcessEnv, readFile?: typeof readFile }} [options]
 */
export async function activeCompressedBlocks(sessionID, options = {}) {
  if (typeof sessionID !== "string" || !SESSION_ID.test(sessionID)) return []
  const read = options.readFile ?? readFile
  let state
  try {
    state = JSON.parse(await read(dcpStatePath(sessionID, options.env), "utf8"))
  } catch {
    return []
  }
  const blocks = state?.prune?.messages?.blocksById
  if (!blocks || typeof blocks !== "object") return []
  const active = []
  for (const [key, block] of Object.entries(blocks)) {
    if (!block || block.active !== true) continue
    const start = parseBoundaryId(block.startId)
    const end = parseBoundaryId(block.endId)
    const blockId = Number.isInteger(block.blockId) ? block.blockId : Number.parseInt(key, 10)
    active.push({
      blockId: Number.isInteger(blockId) ? blockId : 0,
      startId: typeof block.startId === "string" ? block.startId : "",
      endId: typeof block.endId === "string" ? block.endId : "",
      startIndex: start?.kind === "message" ? start.index : null,
      endIndex: end?.kind === "message" ? end.index : null,
    })
  }
  return active
}
