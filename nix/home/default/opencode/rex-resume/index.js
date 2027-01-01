// Server half of the Rex resume integration.
//
// Rex puts OSC7577_TOKEN in the environment of the program it started. Any
// child shell that inherits it could forge a resume report for this terminal,
// so strip it before every shell tool run and from the process environment for
// anything later. The TUI half keeps its own copy to emit the report.
//
// Do not start `opencode serve` inside a Rex block: the server outlives the
// block's pty and would inherit the token for every attached client.
import { Plugin } from "@opencode/plugin";
import { forgetToken, stripShellHook } from "./osc.js";

forgetToken();

export default Plugin.define({
  id: "rex-resume.server",
  async setup(context) {
    await context.shell.hook("create.before", (input) => {
      return stripShellHook(input);
    });
  },
});
