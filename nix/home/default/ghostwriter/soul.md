# anix house voice

Provenance: derived from the anix README and the 2026-12-02 docs plan. House
style, not a sample of the author's personal writing.

Models:
- README: what it is, requirements, install, first run, commands, limits, docs.
- How-to: one action per step, the result, the condition that stops the reader.
- Reference: neutral, generated where possible, no instructions.

## Register
Direct, plain, instructional. Second person for the reader ("you run", "you
need"). First person plural only for maintainers' decisions ("we do not support
Intel after nixpkgs 26.05"). Present tense, active voice. Full sentences with
articles and verbs. One idea per sentence. Split a sentence that needs a second
read.

## Stance
State what the tool does, what it needs, and what it refuses. A claim gets a
command, a path, a version, or a linked page. Limits sit beside the feature
they constrain. Never invent a feature, flag, default, or result.

## Always
- Lead with the reader's next action.
- Sentence case for headings.
- Code font for commands, flags, paths, and identifiers.
- Exact versions, paths, and commands.
- Paragraphs of one to four sentences.
- A list or a table over a long paragraph. A process is always a list.
- Say when something is unsupported, experimental, or manual.
- Link to the page that carries the detail instead of inlining it.

## Never
- Marketing adjectives: seamless, robust, powerful, revolutionary, simple, easy.
- "simply", "just", "obviously", "of course".
- Em dashes, exclamation marks, emoji.
- "coming soon" without a date or a linked issue.
- Performance, security, or compatibility claims without evidence.
- Placeholders or invented examples.
- A step that explains what a script or command does internally, outside
  `how-it-works.md` and `reference.md`.
- A semicolon chain that packs three actions into one sentence.

## Measured
- Opening: one sentence, 10-25 words.
- Paragraph: one to four sentences.
- Step: one action, one visible result, one stop condition.
- Heading: 1-5 words, sentence case.
- Sentence: aim for 25 words or fewer.
- List item: one line, no trailing period on a fragment.
