# rex-block

Build custom blocks for the [Rex](https://www.superlogical.com/rex) terminal in Rust.

This is an unofficial library. It is not made or supported by the makers of Rex.

**Any Rex update may break it.** Rex 1.1 is a preview and its plugin protocol is
undocumented. This library is based on the messages observed between a server and its
plugins, and has been tested with 1.1.0-preview.2 on macOS.

## Example

```rust,no_run
use rex_block::ratatui::buffer::Buffer;
use rex_block::ratatui::style::Stylize;
use rex_block::ratatui::widgets::{Paragraph, Widget};
use rex_block::serde_json::Value;
use rex_block::{Block, Cx, Error, Plugin, Spec};

struct Hello;

impl Block for Hello {
    type Options = Value; // options chosen when the block is created
    type State = (); // saved across restarts

    fn spec() -> Spec {
        Spec::new("demo.rust.hello", "Hello", "Says hello from Rust.")
    }

    fn new(_: Value, _: Option<()>, _: &mut Cx<'_>) -> Result<Self, Error> {
        Ok(Self)
    }

    fn state(&self) {}

    fn draw(&self, buffer: &mut Buffer) {
        Paragraph::new("Hello from Rust".bold().green()).render(buffer.area, buffer);
    }
}

fn main() -> std::io::Result<()> {
    Plugin::new().block::<Hello>().serve()
}
```

Blocks draw into a [ratatui](https://ratatui.rs) buffer, so you can use any ratatui
widget. Implement `call` to add methods, `event` to handle input, `wake` together with
`cx.wake_in(...)` for timers, and `picture` to draw real pixels.

## Run it

Build the program and add it to `~/.config/rex/init.lua` with its full path:

```lua
rex.plugin({ name = "demo.hello", command = { "/path/to/target/release/examples/hello" } })
```

Then:

```sh
rex config reload
rex block new demo.rust.hello.default
```

| Example | Demonstrates |
| --- | --- |
| `hello` | A minimal block |
| `counter` | Options, saved state, keyboard input, methods and an action |
| `clock` | A timer |
| `runs` | Events from other panes in the session |
| `synth` | Sound and pixel graphics |

Sound plays on the machine where the server runs.

`rex_block::process` runs other programs: to the end with `run`, in the background, or
line by line with `follow` while they are still running. It also copies text to the
clipboard and opens a terminal next to a block.

Set `REX_BLOCK_LOG` to a file name to log every message. The log may include text
typed into the block.

## Testing

`rex_block::testing` simulates a Rex server. Tests can open a pane, type, click, close
the pane and read the screen without a real server:

```rust,ignore
let rex = Rex::start(Plugin::new().block::<Counter>());
let pane = rex.open("demo.rust.counter", json!({"start": 3}));
pane.key("arrow_up");
pane.wait_for("4");
rex.restart();
pane.wait_for("4");
```

The simulation covers only the observed protocol, so try your block in Rex as well.

## License

Licensed under either MIT or Apache-2.0, at your option.
