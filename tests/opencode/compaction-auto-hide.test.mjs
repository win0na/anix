import test from "node:test";
import assert from "node:assert/strict";

import {
  autoHideFromOptions,
  collectCompactionRows,
  compactionHeaderLabel,
  effectiveExpanded,
  expandedFromState,
  hasTextSelection,
  isCollapsibleCompaction,
  matchCompactionRows,
  supportedVersion,
  supportsRenderer,
  toggleExpanded,
} from "../../nix/home/default/opencode/compaction-auto-hide/core.js";

function textNode(text) {
  return {
    parent: null,
    content: { chunks: [{ text }] },
    getChildren() {
      return [];
    },
  };
}

function markdownNode(content) {
  return {
    parent: null,
    content,
    blocks() {
      return [];
    },
    getChildren() {
      return [];
    },
  };
}

function dynamicTextNode(text) {
  // OpenTUI's TextRenderable keeps content empty when Solid appends text
  // children to rootTextNode. Children arrive as nested TextNodeRenderables.
  return {
    parent: null,
    content: { chunks: [{ text: "" }] },
    rootTextNode: {
      _children: [
        {
          _children: [text],
          get children() {
            throw new Error("must prefer _children");
          },
        },
      ],
    },
    getChildren() {
      return [];
    },
  };
}

function box(children = []) {
  const node = {
    parent: null,
    visible: true,
    children: [...children],
    getChildren() {
      return [...this.children];
    },
  };
  for (const child of node.children) child.parent = node;
  return node;
}

function append(parent, child) {
  parent.children.push(child);
  child.parent = parent;
  return child;
}

function compactionTree({ label = "Compaction", summary = "summary" } = {}) {
  const left = box();
  const labelNode = textNode(label);
  const content = box([labelNode]);
  const right = box();
  const header = box([left, content, right]);
  const markdown = markdownNode(summary);
  const body = box([markdown]);
  const outer = box([header, body]);
  return { outer, header, content, labelNode, body, markdown };
}

test("reads the autoHide option", () => {
  assert.equal(autoHideFromOptions(undefined), true);
  assert.equal(autoHideFromOptions({}), true);
  assert.equal(autoHideFromOptions({ autoHide: true }), true);
  assert.equal(autoHideFromOptions({ autoHide: false }), false);
});

test("guards the OpenCode version and renderer shape", () => {
  assert.equal(supportedVersion("2.5.1"), true);
  assert.equal(supportedVersion("v2.5.1"), true);
  assert.equal(supportedVersion("2.6.0"), true);
  assert.equal(supportedVersion("3.0.0"), false);
  assert.equal(supportedVersion(undefined), false);

  const renderer = {
    root: {
      getChildren() {
        return [];
      },
    },
    requestRender() {},
  };
  assert.equal(supportsRenderer(renderer), true);
  assert.equal(supportsRenderer({ root: {} }), false);
  assert.equal(supportsRenderer(undefined), false);
});

test("only completed compactions with a non-empty summary can collapse", () => {
  const completed = {
    type: "compaction",
    status: "completed",
    summary: "summary",
    native: null,
  };
  assert.equal(isCollapsibleCompaction(completed), true);
  assert.equal(isCollapsibleCompaction({ ...completed, status: "running" }), false);
  assert.equal(isCollapsibleCompaction({ ...completed, status: "failed" }), false);
  assert.equal(isCollapsibleCompaction({ ...completed, summary: "  " }), false);
  assert.equal(isCollapsibleCompaction({ ...completed, type: "assistant" }), false);
  assert.equal(isCollapsibleCompaction(undefined), false);

  assert.equal(compactionHeaderLabel(completed), "Compaction");
  assert.equal(
    compactionHeaderLabel({
      ...completed,
      native: { messages: [{ role: "user" }] },
    }),
    "Provider compaction",
  );
});

test("auto-hide defaults collapsed and respects per-message overrides", () => {
  const message = {
    type: "compaction",
    status: "completed",
    summary: "summary",
    native: null,
  };
  assert.equal(effectiveExpanded({ autoHide: true, message }), false);
  assert.equal(
    effectiveExpanded({ autoHide: true, override: true, message }),
    true,
  );
  assert.equal(
    effectiveExpanded({ autoHide: false, override: false, message }),
    false,
  );
  assert.equal(effectiveExpanded({ autoHide: false, message }), true);
  assert.equal(
    effectiveExpanded({
      autoHide: true,
      override: false,
      message: { ...message, status: "running" },
    }),
    true,
  );
  assert.equal(
    toggleExpanded({ autoHide: true, message }),
    true,
  );
  assert.equal(
    toggleExpanded({ autoHide: true, override: true, message }),
    false,
  );
});

test("normalizes persisted expanded state", () => {
  assert.deepEqual(
    expandedFromState({ expanded: { a: true, b: false, c: "yes" } }),
    { a: true, b: false },
  );
  assert.deepEqual(expandedFromState(null), {});
  assert.deepEqual(expandedFromState({ expanded: [] }), {});
});

test("extracts compaction rows and ignores unrelated text or malformed rows", () => {
  const tree = compactionTree({ summary: "kept summary" });
  const randomText = textNode("Compaction");
  const randomBox = box([randomText]);
  const markdownNamedCompaction = markdownNode("Compaction");
  const notHeader = box([markdownNamedCompaction]);
  const root = box([tree.outer, randomBox, notHeader]);

  const rows = collectCompactionRows(root);
  assert.equal(rows.length, 1);
  assert.equal(rows[0].label, "Compaction");
  assert.equal(rows[0].summary, "kept summary");
  assert.equal(rows[0].headerBox, tree.header);
  assert.equal(rows[0].bodyBox, tree.body);

  // Hiding the body keeps it discoverable on later scans.
  tree.body.visible = false;
  assert.equal(collectCompactionRows(root).length, 1);
});

test("extracts provider compaction rows", () => {
  const tree = compactionTree({
    label: "Provider compaction",
    summary: "provider summary",
  });
  const rows = collectCompactionRows(box([tree.outer]));
  assert.equal(rows.length, 1);
  assert.equal(rows[0].label, "Provider compaction");
  assert.equal(rows[0].summary, "provider summary");
});

test("reads labels rendered through rootTextNode children", () => {
  const tree = compactionTree();
  const dynamicLabel = dynamicTextNode("Provider compaction");
  tree.content.children = [dynamicLabel];
  dynamicLabel.parent = tree.content;
  const rows = collectCompactionRows(box([tree.outer]));
  assert.equal(rows.length, 1);
  assert.equal(rows[0].label, "Provider compaction");
  assert.equal(rows[0].labelNode, dynamicLabel);
});

test("matches rows to completed messages by label and summary", () => {
  const provider = {
    id: "msg_provider",
    type: "compaction",
    status: "completed",
    summary: "provider summary",
    native: { messages: [{}] },
  };
  const normal = {
    id: "msg_normal",
    type: "compaction",
    status: "completed",
    summary: "normal summary",
    native: null,
  };
  const running = {
    id: "msg_running",
    type: "compaction",
    status: "running",
    summary: "running summary",
  };
  const rows = [
    {
      label: "Provider compaction",
      summary: "provider summary",
      headerBox: "providerHeader",
      bodyBox: "providerBody",
    },
    {
      label: "Compaction",
      summary: "normal summary",
      headerBox: "normalHeader",
      bodyBox: "normalBody",
    },
    {
      label: "Compaction",
      summary: "running summary",
      headerBox: "runningHeader",
      bodyBox: "runningBody",
    },
  ];
  const matches = matchCompactionRows([provider, normal, running], rows);
  assert.deepEqual(
    matches.map(({ row, message }) => [row.headerBox, message.id]),
    [
      ["providerHeader", "msg_provider"],
      ["normalHeader", "msg_normal"],
    ],
  );
});

test("pairs duplicate summaries in order", () => {
  const first = {
    id: "msg_first",
    type: "compaction",
    status: "completed",
    summary: "same",
    native: null,
  };
  const second = { ...first, id: "msg_second" };
  const rows = [
    { label: "Compaction", summary: "same", headerBox: "a", bodyBox: "a_body" },
    { label: "Compaction", summary: "same", headerBox: "b", bodyBox: "b_body" },
  ];
  const matches = matchCompactionRows([first, second], rows);
  assert.deepEqual(
    matches.map(({ row, message }) => [row.headerBox, message.id]),
    [
      ["a", "msg_first"],
      ["b", "msg_second"],
    ],
  );
});

test("detects selected text to avoid toggling on drag selection", () => {
  assert.equal(
    hasTextSelection({
      getSelection: () => ({ getSelectedText: () => "selected" }),
    }),
    true,
  );
  assert.equal(
    hasTextSelection({
      getSelection: () => ({ getSelectedText: () => "" }),
    }),
    false,
  );
  assert.equal(hasTextSelection({}), false);
  assert.equal(
    hasTextSelection({
      getSelection: () => {
        throw new Error("no renderer");
      },
    }),
    false,
  );
});
