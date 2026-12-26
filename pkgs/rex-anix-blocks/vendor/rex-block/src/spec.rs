//! Describes a block type in the format expected by `block_creator.list`.

use serde_json::{Map, Value, json};

/// The method and event that the library adds to every block.
pub const SCREEN: &str = "screen";
pub const CHANGED: &str = "changed";

/// Rex 1.1 gives every block it draws the methods of a terminal, and rejects block
/// types that define a method with the same name.
const TERMINAL: [&str; 23] = [
    "blob_read",
    "clear",
    "clipboard_read",
    "download_begin",
    "drop",
    "format",
    "input",
    "input_mode",
    "list_dir",
    "modes",
    "ports",
    "process",
    "program_resume_records",
    "program_status",
    "pwd",
    "reset",
    "resize",
    "set_theme",
    "size",
    "title",
    "upload_begin",
    "write",
    "drag",
];

#[derive(Clone, Debug)]
pub struct Spec {
    creator: String,
    title: String,
    description: String,
    options: Value,
    methods: Vec<Method>,
    events: Map<String, Value>,
    releases: bool,
    closing: bool,
    mouse: bool,
    movement: bool,
    open: Option<Value>,
}

#[derive(Clone, Debug)]
pub struct Method {
    name: String,
    description: String,
    args: Value,
    result: Value,
    actions: Vec<Value>,
}

impl Spec {
    /// `creator` identifies the block type, such as `com.example.counter`. Users
    /// create blocks from its default flavor, `CREATOR.default`.
    pub fn new(creator: &str, title: &str, description: &str) -> Self {
        Self {
            creator: creator.into(),
            title: title.into(),
            description: description.into(),
            options: object(json!({})),
            methods: Vec::new(),
            events: Map::new(),
            releases: false,
            closing: false,
            mouse: false,
            movement: false,
            open: None,
        }
    }

    /// Requests key release events, which games need. Whether they arrive depends on
    /// the client: `rex send-key` does not send any.
    pub fn releases(mut self) -> Self {
        self.releases = true;
        self
    }

    /// Requests mouse clicks and scrolling. Users then need a modifier key to select
    /// text in the block.
    pub fn mouse(mut self) -> Self {
        self.mouse = true;
        self
    }

    /// Like [`Spec::mouse`], and also reports every movement of the mouse over the
    /// block, for example to show details under the pointer.
    pub fn mouse_movement(mut self) -> Self {
        (self.mouse, self.movement) = (true, true);
        self
    }

    /// Whether the block wants mouse clicks, and whether it wants movement too.
    pub(crate) fn wants_mouse(&self) -> (bool, bool) {
        (self.mouse, self.movement)
    }

    /// Tells the block when the user closes the pane or undoes that, with
    /// [`Event::Closed`](crate::Event::Closed) and [`Event::Shown`](crate::Event::Shown). Use it for blocks that play sound. While such a block is
    /// open, the library runs one extra process, `rex events`.
    pub fn closing(mut self) -> Self {
        self.closing = true;
        self
    }

    pub(crate) fn wants_closing(&self) -> bool {
        self.closing
    }

    pub(crate) fn wants_releases(&self) -> bool {
        self.releases
    }

    /// JSON Schema properties for the options. Rex 1.0.1 displays them but does not
    /// validate against them; `Block::Options` does the validation.
    pub fn options(mut self, properties: Value) -> Self {
        self.options = object(properties);
        self
    }

    /// The types this flavor can open, as the list of claims in
    /// `block_creator.list`. Rex 1.1.0-preview.4 (`api_revision` 69) reads
    /// `open` on each flavor; a flavor that claims no types leaves it out.
    pub fn open(mut self, claims: Value) -> Self {
        self.open = Some(claims);
        self
    }

    pub fn method(mut self, method: Method) -> Self {
        self.methods.push(method);
        self
    }

    pub fn event(mut self, name: &str, properties: Value) -> Self {
        self.events.insert(name.into(), object(properties));
        self
    }

    pub fn creator(&self) -> &str {
        &self.creator
    }

    pub fn flavor(&self) -> String {
        format!("{}.default", self.creator)
    }

    pub fn has_method(&self, name: &str) -> bool {
        name == SCREEN || self.methods.iter().any(|m| m.name == name)
    }

    pub fn has_event(&self, name: &str) -> bool {
        name == CHANGED || self.events.contains_key(name)
    }

    /// Rex 1.0.1 accepts a creator with an invalid name, but can then no longer create
    /// or restore any session. Invalid names must therefore be rejected here.
    pub fn check(&self) -> Result<(), String> {
        let name = &self.creator;
        let ok = |label: &str| {
            !label.is_empty()
                && label
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
                && !label.starts_with('-')
                && !label.ends_with('-')
        };
        if !name.contains('.') || !name.split('.').all(ok) {
            return Err(format!(
                "creator name {name:?}: use at least two labels separated by dots, containing only a-z, 0-9 and -"
            ));
        }
        if name.starts_with("com.superlogical.") {
            return Err(format!("creator name {name:?} is reserved by Rex"));
        }
        if self.title.is_empty() || self.description.is_empty() {
            return Err(format!("{name}: Rex wants a title and a description"));
        }
        let mut seen = vec![SCREEN];
        for m in &self.methods {
            if seen.contains(&m.name.as_str()) {
                return Err(format!("{name}: method {:?} is there twice", m.name));
            }
            if TERMINAL.contains(&m.name.as_str()) {
                return Err(format!(
                    "{name}: method {:?} is one of Rex's own from Server 1.1 on",
                    m.name
                ));
            }
            seen.push(&m.name);
        }
        if self.events.contains_key(CHANGED) {
            return Err(format!("{name}: the library declares {CHANGED:?} itself"));
        }
        Ok(())
    }

    /// Rex 1.1 adds the creator's name to the flavor's name by itself, needs to know
    /// that the block draws like a terminal program, and does not use `changed`.
    pub(crate) fn for_pipes(&self) -> Value {
        let mut v = self.to_json();
        if let Some(flavor) = v["flavors"][0].as_object_mut() {
            flavor.remove("flavor");
            flavor.insert("ui".into(), json!(["terminal"]));
            if let Some(open) = &self.open {
                flavor.insert("open".into(), open.clone());
            }
        }
        if let Some(events) = v["api"]["events"].as_object_mut() {
            events.remove(CHANGED);
        }
        v
    }

    pub fn to_json(&self) -> Value {
        let screen = Method::new(SCREEN, "Render the block as text at the given size.")
            .args(json!({
                "columns": {"type": "integer", "description": "Defaults to 80."},
                "rows": {"type": "integer", "description": "Defaults to 24."},
                "format": {"type": "string", "enum": ["text", "ansi"], "description": "Defaults to text."},
            }))
            .returns(json!({
                "columns": {"type": "integer"},
                "rows": {"type": "integer"},
                "lines": {"type": "array", "items": {"type": "string"}},
            }));
        let methods: Map<_, _> = self
            .methods
            .iter()
            .chain([&screen])
            .map(|m| (m.name.clone(), m.to_json()))
            .collect();
        let mut events = self.events.clone();
        events.insert(CHANGED.into(), object(json!({})));
        let mut flavor = json!({
            "name": "default",
            "flavor": self.flavor(),
            "title": self.title,
            "description": self.description,
            "options_schema": self.options,
        });
        if let (Some(open), Some(object)) = (&self.open, flavor.as_object_mut()) {
            object.insert("open".into(), open.clone());
        }
        json!({
            "name": self.creator,
            "title": self.title,
            "description": self.description,
            "flavors": [flavor],
            "api": {"methods": methods, "events": events},
        })
    }
}

impl Method {
    pub fn new(name: &str, description: &str) -> Self {
        Self {
            name: name.into(),
            description: description.into(),
            args: object(json!({})),
            result: json!({"type": "object"}),
            actions: Vec::new(),
        }
    }

    pub fn args(mut self, properties: Value) -> Self {
        self.args = object(properties);
        self
    }

    pub fn returns(mut self, properties: Value) -> Self {
        self.result = object(properties);
        self
    }

    /// For results whose format is defined elsewhere or has too many fields to list.
    pub fn returns_anything(mut self) -> Self {
        self.result = json!({"type": "object"});
        self
    }

    /// An action that users can run, for example from the command palette. It calls
    /// the method with the fixed arguments in `args`. Rex hides an action that has the
    /// same name as its method and also sets `args`.
    pub fn action(mut self, name: &str, title: &str, args: Value) -> Self {
        let mut action = json!({"name": name, "title": title});
        if !args.is_null() {
            action["args"] = args;
        }
        self.actions.push(action);
        self
    }

    fn to_json(&self) -> Value {
        let mut v = json!({
            "description": self.description,
            "input_schema": self.args,
            "output_schema": self.result,
        });
        if !self.actions.is_empty() {
            v["actions"] = json!(self.actions);
        }
        v
    }
}

fn object(properties: Value) -> Value {
    json!({"type": "object", "properties": properties, "additionalProperties": false})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_names_that_break_the_server() {
        let check = |n: &str| Spec::new(n, "T", "D").check();
        assert_eq!(check("com.example.counter"), Ok(()));
        assert_eq!(check("com.my-name.x9"), Ok(()));
        for bad in [
            "com.my_name.x",
            "com.Example.x",
            "counter",
            "com..x",
            "com.x.",
            "com.-x",
            "",
            "com.superlogical.terminal",
        ] {
            assert!(check(bad).is_err(), "{bad:?} should be refused");
        }
    }

    #[test]
    fn wants_a_title_and_a_description() {
        assert!(Spec::new("a.b", "", "D").check().is_err());
        assert!(Spec::new("a.b", "T", "").check().is_err());
    }

    #[test]
    fn refuses_a_method_twice_and_the_librarys_own() {
        let spec = |a, b| {
            Spec::new("a.b", "T", "D")
                .method(Method::new(a, ""))
                .method(Method::new(b, ""))
                .check()
        };
        assert_eq!(spec("one", "two"), Ok(()));
        assert!(spec("one", "one").is_err());
        assert!(spec("one", "screen").is_err());
        assert!(spec("one", "reset").is_err());
    }

    #[test]
    fn describes_open_claims_in_both_json_forms() {
        let claims = json!([{"types": ["text/*"], "rank": "default", "many": true}]);
        let spec =
            Spec::new("com.winona.anix.viewer", "Viewer", "Shows files.").open(claims.clone());
        let full = spec.to_json();
        assert_eq!(full["flavors"][0]["open"], claims);
        assert_eq!(
            full["flavors"][0]["flavor"],
            "com.winona.anix.viewer.default"
        );
        let pipes = spec.for_pipes();
        assert_eq!(pipes["flavors"][0]["open"], claims);
        assert_eq!(pipes["flavors"][0]["name"], "default");
        assert_eq!(pipes["flavors"][0]["ui"], json!(["terminal"]));
        assert!(pipes["flavors"][0].get("flavor").is_none());
        assert!(pipes["api"]["events"].get("changed").is_none());
        assert!(full["api"]["events"].get("changed").is_some());

        let plain = Spec::new("com.example.plain", "Plain", "No claims.");
        assert!(plain.to_json()["flavors"][0].get("open").is_none());
        assert!(plain.for_pipes()["flavors"][0].get("open").is_none());
    }

    #[test]
    fn describes_itself_as_the_server_wants() {
        let v = Spec::new("a.b", "Title", "What it does")
            .method(Method::new("add", "Add").action("add_one", "Add One", json!({"by": 1})))
            .event("full", json!({"n": {"type": "integer"}}))
            .to_json();
        assert_eq!(v["name"], "a.b");
        assert_eq!(v["flavors"][0]["flavor"], "a.b.default");
        assert_eq!(
            v["api"]["methods"]["add"]["actions"][0],
            json!({"name": "add_one", "title": "Add One", "args": {"by": 1}})
        );
        assert!(v["api"]["methods"]["screen"].is_object());
        assert_eq!(v["api"]["events"]["full"]["type"], "object");
        assert!(v["api"]["events"]["changed"].is_object());
    }
}
