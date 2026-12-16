// Native compaction rows are rendered by OpenCode itself, with no plugin slot
// for the transcript. The TUI plugin locates completed compaction bodies in
// the renderer tree, collapses them by default, and toggles them on header
// clicks. These helpers stay independent of the renderer so the matching and
// persisted state rules can be tested with plain objects.

const HEADER_LABELS = new Set(["Compaction", "Provider compaction"]);
const MAX_VISITED_NODES = 50_000;

export function autoHideFromOptions(options) {
  return options?.autoHide !== false;
}

export function supportedVersion(version) {
  return typeof version === "string" && /^v?2\./.test(version.trim());
}

export function supportsRenderer(renderer) {
  return Boolean(
    renderer &&
      renderer.root &&
      typeof renderer.root.getChildren === "function" &&
      typeof renderer.requestRender === "function",
  );
}

export function isCollapsibleCompaction(message) {
  return (
    message?.type === "compaction" &&
    message.status === "completed" &&
    typeof message.summary === "string" &&
    message.summary.trim().length > 0
  );
}

export function compactionHeaderLabel(message) {
  return message?.status === "completed" && message.native?.messages
    ? "Provider compaction"
    : "Compaction";
}

export function effectiveExpanded({ autoHide = true, override, message } = {}) {
  if (!isCollapsibleCompaction(message)) return true;
  if (typeof override === "boolean") return override;
  return !autoHide;
}

export function toggleExpanded({ autoHide = true, override, message } = {}) {
  if (!isCollapsibleCompaction(message)) return true;
  return !effectiveExpanded({ autoHide, override, message });
}

export function expandedFromState(state) {
  const expanded = state?.expanded;
  if (!expanded || typeof expanded !== "object" || Array.isArray(expanded)) {
    return {};
  }
  const result = {};
  for (const [messageID, value] of Object.entries(expanded)) {
    if (typeof value === "boolean") result[messageID] = value;
  }
  return result;
}

export function hasTextSelection(renderer) {
  try {
    return Boolean(renderer?.getSelection?.()?.getSelectedText?.());
  } catch {
    return false;
  }
}

function childrenOf(node) {
  try {
    return typeof node?.getChildren === "function" ? node.getChildren() : [];
  } catch {
    return [];
  }
}

function markdownContent(node) {
  try {
    return typeof node?.content === "string" && "blocks" in node
      ? node.content
      : undefined;
  } catch {
    return undefined;
  }
}

function isMarkdownNode(node) {
  return markdownContent(node) !== undefined;
}

function chunksText(chunks) {
  if (!Array.isArray(chunks)) return undefined;
  return chunks
    .map((chunk) =>
      typeof chunk === "string" ? chunk : String(chunk?.text ?? ""),
    )
    .join("");
}

function appendTextNodeChildren(item, parts, depth = 0) {
  if (depth > 16) return;
  if (typeof item === "string") {
    parts.push(item);
    return;
  }
  if (!item || typeof item !== "object") return;

  const nested = Array.isArray(item._children)
    ? item._children
    : item.children;
  if (Array.isArray(nested)) {
    for (const child of nested) {
      appendTextNodeChildren(child, parts, depth + 1);
    }
    return;
  }

  const chunks = item.chunks ?? item._text?.chunks;
  const text = chunksText(chunks);
  if (text) parts.push(text);
}

function readTextNode(node) {
  try {
    const content = node?.content;
    if (typeof content === "string") return undefined;

    const staticChunks = content?.chunks ?? node?.chunks;
    const staticText = chunksText(staticChunks);
    if (staticText) return staticText;

    // Solid inserts dynamic text as children of the TextRenderable's text
    // node. OpenTUI keeps the public `content` getter empty in that case and
    // composes the native text buffer from `rootTextNode` during layout.
    const root = node?.rootTextNode;
    const rootChildren = Array.isArray(root?._children)
      ? root._children
      : root?.children;
    if (Array.isArray(rootChildren) && rootChildren.length > 0) {
      const parts = [];
      for (const child of rootChildren) {
        appendTextNodeChildren(child, parts);
      }
      if (parts.length > 0) return parts.join("");
    }
  } catch {
    // Reading a destroyed or non-text renderable must not abort a scan.
  }
  return undefined;
}

function findMarkdown(node, seen = new Set()) {
  if (!node || seen.has(node)) return null;
  seen.add(node);
  if (isMarkdownNode(node)) return node;
  for (const child of childrenOf(node)) {
    const found = findMarkdown(child, seen);
    if (found) return found;
  }
  return null;
}

function rowFromLabel(labelNode, label) {
  const contentBox = labelNode?.parent;
  const headerBox = contentBox?.parent;
  const outerBox = headerBox?.parent;
  if (!contentBox || !headerBox || !outerBox) return null;

  // Host shape from OpenCode 2.5.1:
  // outer box > [header row [left rule, label content, right rule], body box].
  // Requiring this exact shape avoids matching user text or markdown content
  // that happens to say "Compaction".
  const headerChildren = childrenOf(headerBox);
  if (headerChildren.length !== 3 || headerChildren[1] !== contentBox) {
    return null;
  }
  const outerChildren = childrenOf(outerBox);
  if (outerChildren[0] !== headerBox) return null;

  const bodyBox =
    outerChildren.find((child) => child !== headerBox) ?? null;
  const markdown = bodyBox ? findMarkdown(bodyBox) : null;
  const summary = markdownContent(markdown);
  if (!bodyBox || summary === undefined) return null;

  return {
    label,
    labelNode,
    contentBox,
    headerBox,
    outerBox,
    bodyBox,
    markdown,
    summary,
  };
}

export function collectCompactionRows(root) {
  const rows = [];
  if (!root) return rows;
  const seen = new Set();
  const stack = [root];
  let visited = 0;

  while (stack.length > 0 && visited < MAX_VISITED_NODES) {
    const node = stack.pop();
    if (!node || seen.has(node)) continue;
    seen.add(node);
    visited++;

    const text = readTextNode(node);
    if (text !== undefined) {
      const label = text.trim();
      if (HEADER_LABELS.has(label)) {
        const row = rowFromLabel(node, label);
        if (row) rows.push(row);
      }
    }

    const children = childrenOf(node);
    for (let index = children.length - 1; index >= 0; index--) {
      stack.push(children[index]);
    }
  }

  return rows;
}

export function matchCompactionRows(messages, rows) {
  const eligible = Array.isArray(messages)
    ? messages.filter(isCollapsibleCompaction)
    : [];
  const used = new Set();
  const matches = [];

  for (const row of rows) {
    let matchIndex = -1;
    for (let index = 0; index < eligible.length; index++) {
      if (used.has(index)) continue;
      const message = eligible[index];
      if (compactionHeaderLabel(message) !== row.label) continue;
      if (message.summary.trim() !== row.summary) continue;
      matchIndex = index;
      break;
    }
    if (matchIndex === -1) continue;
    used.add(matchIndex);
    matches.push({ row, message: eligible[matchIndex] });
  }

  return matches;
}
