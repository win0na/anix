import { Plugin } from "@opencode/plugin/tui";
import { createScrollbarSync } from "./core.js";

// cli.json keeps session.scrollbar true. This plugin hides it in a narrow or
// portrait terminal and restores it when the terminal becomes wide.
export default Plugin.define({
  id: "scrollbar-orientation",
  setup(context) {
    const readSize = () => [
      process.stdout.columns || context.renderer.width,
      process.stdout.rows || context.renderer.height,
    ];
    return createScrollbarSync({
      readSize,
      dispatch: () => context.keymap.dispatch("session.toggle.scrollbar"),
      subscribe: (callback) => {
        process.stdout.on("resize", callback);
        return () => process.stdout.off("resize", callback);
      },
    });
  },
});
