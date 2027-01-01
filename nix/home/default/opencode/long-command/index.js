import { readFileSync } from "node:fs"

const policy = (sessionID) => `The deepwork workflow is active for this session. Use its router head and
progress file; do not restate the deepwork instructions.

This is a long-running session. Do not restart it and do not recap history that
is already in the transcript. Apply this policy to the remainder.

First, establish the remainder:
- Read the deepwork router head and its progress file. If the head is missing,
  create it as the deepwork workflow describes; do not reconstruct the
  transcript.
- State the one-sentence goal for the work still ahead and the boundary at which
  you will stop.
- Check the context budget:
  \`opencode api get /api/experimental/session/${sessionID}/context/usage\`
  Report \`estimatedTotal\`, \`compactionCount\`, and \`window.compactionTrigger\`.

Then decide:
- If \`compactionCount\` is 2 or more, or \`estimatedTotal\` is near 400k, do not
  start new work. Finish the current atomic step, update the progress file, and
  hand off to a fresh session.
- If most of the context is already compressed summaries, do not compress again.
  Hand off.

Context rules for the remainder:
- DCP compresses automatically at its soft limits (160k max / 120k min). Above
  the max, the context-limit warning is mandatory when an eligible raw span
  exists: fold the oldest closed raw messages after the last active compressed
  block before continuing, even mid-task. At the min, scheduled and iteration
  reminders keep context from drifting. Never use a block ID as a boundary or
  fold an existing summary; the dcp-fix compress guard rejects ranges that
  touch active blocks.
- If only summaries or the active working set remain, skip compression and let
  native compaction reset the session. Keep the active working set.
- \`/dcp-compress\` remains available at a phase boundary. Make one pass over a
  closed raw span after any active block, then stop; if no eligible raw span
  exists, say the session should be handed off.
- Native compaction at 400k with a 20k retained tail is the hard backstop. If it
  fires, accept the new baseline and continue from the progress file; do not
  rebuild the old transcript.
- Work from artifacts, not memory. Do not re-read files or logs already
  distilled in the progress file. Delegate new exploration to subagents and
  require 1-2k-token summaries.
- Keep large tool output out of the main context: scope reads and searches, and
  inspect the saved output file for truncated shell results instead of dumping
  whole files or logs.

Working rules stay unchanged: fff for search, focused checks while editing, the
full gate before a signed commit, one concern per commit, and leave unrelated
dirty files alone.

At the boundary: update the progress file with the objective, decisions,
completed and active work, blockers, next move, and relevant files. Start the
next session from it; do not fork.

First response: the remaining phase goal, the boundary, and the context numbers.
Do not restate this prompt.`

const routerHead = (sessionID) =>
  `Your deepwork router head is \`.slim/deepwork/${sessionID}.md\`; the skill covers setup, planning, gates, and state rules.`

async function deepworkInstructions(ctx) {
  const result = await ctx.skill.list()
  const skills = Array.isArray(result) ? result : (result?.data ?? [])
  const skill = skills.find((item) => item.id === "deepwork")
  if (skill?.content?.trim()) return skill.content.trim()
  if (skill?.path) {
    return readFileSync(skill.path, "utf8")
      .replace(/^---\r?\n[\s\S]*?\r?\n---\r?\n?/, "")
      .trim()
  }
  return ""
}

const plugin = {
  id: "long-command",
  async setup(ctx) {
    await ctx.command.transform((editor) => {
      editor.add({
        name: "long",
        description: "Activate deepwork and apply the long-session policy to this session",
        execute: async ({ sessionID, prompt, delivery }) => {
          const task = (prompt?.text ?? "").trim()
          if (!task) {
            await ctx.session.prompt({
              sessionID,
              text: "What task should `/long` manage? Run `/long <task>`.",
              delivery,
            })
            return
          }
          const instructions = await deepworkInstructions(ctx)
          if (!instructions) {
            await ctx.session.prompt({
              sessionID,
              text: "The deepwork skill is not available. Enable it before using `/long`.",
              delivery,
            })
            return
          }
          const text = [
            instructions,
            "",
            routerHead(sessionID),
            "",
            "Task:",
            task,
            "",
            policy(sessionID),
          ].join("\n")
          await ctx.session.prompt({ ...prompt, sessionID, text, delivery })
        },
      })
    })
  },
}

export default plugin
