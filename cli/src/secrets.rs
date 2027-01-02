use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{anyhow, bail, Context, Result};
use serde::Serialize;

use crate::config;
use crate::doctor::{Check, CheckStatus, DoctorReport};
use crate::util;

#[derive(Debug, Clone)]
pub struct SecretsContext {
    pub root: PathBuf,
    pub state_dir: PathBuf,
    pub bin_dir: Option<PathBuf>,
}

impl SecretsContext {
    pub fn current() -> Self {
        Self {
            root: config::config_root(),
            state_dir: config::state_dir(),
            bin_dir: None,
        }
    }

    pub fn secrets_dir(&self) -> PathBuf {
        self.root.join("secrets")
    }

    pub fn secrets_file(&self) -> PathBuf {
        self.secrets_dir().join("secrets.yaml")
    }

    pub fn sops_config(&self) -> PathBuf {
        self.root.join(".sops.yaml")
    }

    pub fn age_key(&self) -> PathBuf {
        self.state_dir.join("secrets/age.key")
    }

    pub fn recovery_key(&self) -> PathBuf {
        self.state_dir.join("secrets/recovery.key")
    }

    fn command(&self, program: &str) -> Command {
        util::command(program, self.bin_dir.as_deref())
    }

    fn sops_command(&self) -> Command {
        let mut command = self.command("sops");
        if std::env::var_os("SOPS_AGE_KEY_FILE").is_none() && self.age_key().is_file() {
            command.env("SOPS_AGE_KEY_FILE", self.age_key());
        }
        command
    }

    fn find_program(&self, program: &str) -> Option<PathBuf> {
        util::find_in_path(program, self.bin_dir.as_deref())
    }
}

pub fn is_age_recipient(value: &str) -> bool {
    let trimmed = value.trim();
    trimmed.starts_with("age1")
        && (20..=128).contains(&trimmed.len())
        && trimmed
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
}

fn strip_yaml_comment(line: &str) -> &str {
    let bytes = line.as_bytes();
    let mut quote: Option<u8> = None;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if q == b'"' && b == b'\\' {
                i += 2;
                continue;
            }
            if b == q {
                if q == b'\'' && i + 1 < bytes.len() && bytes[i + 1] == b'\'' {
                    i += 2;
                    continue;
                }
                quote = None;
            }
        } else if b == b'"' || b == b'\'' {
            quote = Some(b);
        } else if b == b'#' && (i == 0 || bytes[i - 1].is_ascii_whitespace()) {
            return &line[..i];
        }
        i += 1;
    }
    line
}

fn indent_of(line: &str) -> usize {
    line.chars().take_while(|c| *c == ' ').count()
}

fn top_level_mapping_key(line: &str) -> Option<String> {
    if indent_of(line) != 0 {
        return None;
    }
    let code = strip_yaml_comment(line);
    let trimmed = code.trim();
    if trimmed.is_empty()
        || trimmed.starts_with('-')
        || trimmed == "---"
        || trimmed == "..."
        || trimmed.starts_with(']')
        || trimmed.starts_with('}')
        || trimmed.starts_with(',')
    {
        return None;
    }
    let colon = trimmed.find(':')?;
    let key = trimmed[..colon].trim();
    if key.is_empty() {
        return None;
    }
    Some(key.trim_matches(['\'', '"']).to_string())
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum CreationRulesLayout {
    Missing,
    Block { start: usize, end: usize },
    EmptyFlow { line: usize },
    InlineFlow { line: usize },
}

fn creation_rules_layout(lines: &[String]) -> Result<CreationRulesLayout> {
    let mut found = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        if top_level_mapping_key(line).as_deref() == Some("creation_rules") {
            found.push(i);
        }
    }
    if found.len() > 1 {
        bail!("invalid .sops.yaml: duplicate top-level creation_rules key");
    }
    let Some(&start) = found.first() else {
        return Ok(CreationRulesLayout::Missing);
    };
    let code = strip_yaml_comment(&lines[start]);
    let trimmed = code.trim();
    let colon = trimmed
        .find(':')
        .ok_or_else(|| anyhow!("invalid .sops.yaml: malformed creation_rules key"))?;
    let value = trimmed[colon + 1..].trim();
    let next_top = (start + 1..lines.len())
        .find(|i| top_level_mapping_key(&lines[*i]).is_some())
        .unwrap_or(lines.len());
    if value.is_empty() {
        return Ok(CreationRulesLayout::Block {
            start,
            end: next_top,
        });
    }
    if value == "[]" {
        let has_block_children = (start + 1..next_top)
            .any(|i| !strip_yaml_comment(&lines[i]).trim().is_empty());
        if has_block_children {
            bail!("invalid .sops.yaml: creation_rules: [] cannot be mixed with block entries");
        }
        return Ok(CreationRulesLayout::EmptyFlow { line: start });
    }
    Ok(CreationRulesLayout::InlineFlow { line: start })
}

#[derive(Debug, Clone)]
struct CreationRuleEntry {
    start: usize,
    end: usize,
    flow_form: bool,
}

fn creation_rule_entries(
    lines: &[String],
    start: usize,
    end: usize,
) -> Result<Vec<CreationRuleEntry>> {
    let Some(first) = (start + 1..end)
        .find(|i| !strip_yaml_comment(&lines[*i]).trim().is_empty())
    else {
        return Ok(Vec::new());
    };
    let first_trim = strip_yaml_comment(&lines[first]).trim_start().to_string();
    if !first_trim.starts_with('-') {
        bail!(
            "unsupported creation_rules block at line {}: expected block sequence entries",
            first + 1
        );
    }
    let item_indent = indent_of(&lines[first]);
    let mut starts = Vec::new();
    for i in first..end {
        let code = strip_yaml_comment(&lines[i]);
        let trimmed = code.trim();
        if trimmed.is_empty() {
            continue;
        }
        let ind = indent_of(&lines[i]);
        if ind < item_indent {
            bail!(
                "unsupported creation_rules layout at line {}: unexpected indentation",
                i + 1
            );
        }
        if ind == item_indent && trimmed.starts_with('-') {
            starts.push(i);
        }
    }
    let mut entries = Vec::new();
    for (pos, &s) in starts.iter().enumerate() {
        let e = starts.get(pos + 1).copied().unwrap_or(end);
        let code = strip_yaml_comment(&lines[s]);
        let trimmed = code.trim_start();
        let after = trimmed.strip_prefix('-').unwrap_or(trimmed).trim_start();
        let flow_form = after.starts_with('{') || after.starts_with('[');
        entries.push(CreationRuleEntry {
            start: s,
            end: e,
            flow_form,
        });
    }
    Ok(entries)
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum RecipientRef {
    Age(String),
    Alias(String),
}

type AnchorMap = std::collections::HashMap<String, Vec<RecipientRef>>;

#[derive(Debug, Clone)]
struct RefSpan {
    start: usize,
    end: usize,
    reference: RecipientRef,
}

fn is_ref_name_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'-'
}

fn scan_ref_spans(text: &str) -> Vec<RefSpan> {
    let bytes = text.as_bytes();
    let mut spans = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'*' {
            let start = i;
            i += 1;
            let name_start = i;
            while i < bytes.len() && is_ref_name_byte(bytes[i]) {
                i += 1;
            }
            if i > name_start {
                spans.push(RefSpan {
                    start,
                    end: i,
                    reference: RecipientRef::Alias(text[name_start..i].to_string()),
                });
            } else {
                i = start + 1;
            }
        } else if bytes[i] == b'&' {
            i += 1;
            while i < bytes.len() && is_ref_name_byte(bytes[i]) {
                i += 1;
            }
        } else if bytes[i].is_ascii_alphanumeric() {
            let start = i;
            while i < bytes.len()
                && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_')
            {
                i += 1;
            }
            let token = &text[start..i];
            if is_age_recipient(token) {
                spans.push(RefSpan {
                    start,
                    end: i,
                    reference: RecipientRef::Age(token.to_string()),
                });
            }
        } else {
            i += 1;
        }
    }
    spans
}

fn recipient_refs_in_text(text: &str) -> Vec<RecipientRef> {
    scan_ref_spans(text)
        .into_iter()
        .map(|span| span.reference)
        .collect()
}

fn age_tokens_in_text(text: &str) -> Vec<String> {
    scan_ref_spans(text)
        .into_iter()
        .filter_map(|span| match span.reference {
            RecipientRef::Age(key) => Some(key),
            RecipientRef::Alias(_) => None,
        })
        .collect()
}

fn anchor_defs(code: &str) -> Vec<(String, usize)> {
    let bytes = code.as_bytes();
    let mut defs = Vec::new();
    let mut quote: Option<u8> = None;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if q == b'"' && b == b'\\' {
                i += 2;
                continue;
            }
            if b == q {
                if q == b'\'' && i + 1 < bytes.len() && bytes[i + 1] == b'\'' {
                    i += 2;
                    continue;
                }
                quote = None;
            }
            i += 1;
            continue;
        }
        if b == b'"' || b == b'\'' {
            quote = Some(b);
            i += 1;
            continue;
        }
        if b == b'&' {
            let boundary = i == 0
                || bytes[i - 1].is_ascii_whitespace()
                || matches!(bytes[i - 1], b'[' | b'{' | b',');
            if boundary {
                let name_start = i + 1;
                let mut j = name_start;
                while j < bytes.len() && is_ref_name_byte(bytes[j]) {
                    j += 1;
                }
                if j > name_start {
                    defs.push((code[name_start..j].to_string(), j));
                    i = j;
                    continue;
                }
            }
        }
        i += 1;
    }
    defs
}

fn collect_anchors(lines: &[String]) -> AnchorMap {
    let mut anchors: AnchorMap = std::collections::HashMap::new();
    for (i, line) in lines.iter().enumerate() {
        let code = strip_yaml_comment(line);
        if code.trim().is_empty() {
            continue;
        }
        for (name, after) in anchor_defs(code) {
            let mut refs = recipient_refs_in_text(&code[after..]);
            if refs.is_empty() {
                let base_indent = indent_of(line);
                let mut j = i + 1;
                while j < lines.len() {
                    let c = strip_yaml_comment(&lines[j]);
                    if c.trim().is_empty() {
                        j += 1;
                        continue;
                    }
                    if indent_of(&lines[j]) <= base_indent {
                        break;
                    }
                    refs.extend(recipient_refs_in_text(c));
                    j += 1;
                }
            }
            if !refs.is_empty() {
                anchors.insert(name, refs);
            }
        }
    }
    anchors
}

fn resolve_ref_list(refs: &[RecipientRef], anchors: &AnchorMap) -> Vec<String> {
    let mut out = Vec::new();
    let mut stack = Vec::new();
    resolve_refs_inner(refs, anchors, &mut stack, &mut out);
    out
}

fn resolve_refs_inner(
    refs: &[RecipientRef],
    anchors: &AnchorMap,
    stack: &mut Vec<String>,
    out: &mut Vec<String>,
) {
    for reference in refs {
        match reference {
            RecipientRef::Age(key) => {
                if !out.iter().any(|item| item == key) {
                    out.push(key.clone());
                }
            }
            RecipientRef::Alias(name) => {
                if stack.iter().any(|item| item == name) {
                    continue;
                }
                if let Some(inner) = anchors.get(name) {
                    stack.push(name.clone());
                    resolve_refs_inner(inner, anchors, stack, out);
                    stack.pop();
                }
            }
        }
    }
}

fn skip_leading_anchors(mut value: &str) -> &str {
    loop {
        value = value.trim_start();
        if let Some(after) = value.strip_prefix('&') {
            let name_len = after
                .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-'))
                .unwrap_or(after.len());
            if name_len == 0 {
                return value;
            }
            value = &after[name_len..];
            if value.trim_start().is_empty() {
                return "";
            }
            continue;
        }
        return value;
    }
}

fn leading_anchor_prefix_len(raw: &str) -> usize {
    let bytes = raw.as_bytes();
    let mut i = 0;
    loop {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i < bytes.len() && bytes[i] == b'&' {
            let mut j = i + 1;
            while j < bytes.len() && is_ref_name_byte(bytes[j]) {
                j += 1;
            }
            if j > i + 1 {
                i = j;
                while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                    i += 1;
                }
                continue;
            }
        }
        return i;
    }
}

fn is_block_scalar_indicator(token: &str) -> bool {
    let mut chars = token.chars();
    matches!(chars.next(), Some('|') | Some('>'))
        && chars.all(|c| c.is_ascii_digit() || c == '+' || c == '-')
}

#[derive(Debug, Clone)]
struct AgeKeyLine {
    key_col: usize,
    colon_col: usize,
}

fn parse_age_key_line(line: &str) -> Option<AgeKeyLine> {
    let code = strip_yaml_comment(line);
    let indent = indent_of(line);
    if indent > code.len() {
        return None;
    }
    let trimmed = &code[indent..];
    let (key_col, key_part) = if let Some(after_dash) = trimmed.strip_prefix('-') {
        let ws = after_dash.len() - after_dash.trim_start().len();
        if ws == 0 && !after_dash.is_empty() {
            (indent, trimmed)
        } else {
            (indent + 1 + ws, &after_dash[ws..])
        }
    } else {
        (indent, trimmed)
    };
    if !key_part.starts_with("age") {
        return None;
    }
    let after_age = &key_part[3..];
    let ws = after_age.len() - after_age.trim_start().len();
    let colon_part = &after_age[ws..];
    if !colon_part.starts_with(':') {
        return None;
    }
    let colon_col = key_col + 3 + ws;
    Some(AgeKeyLine {
        key_col,
        colon_col,
    })
}

#[derive(Debug, Clone)]
enum AgeValueKind {
    Inline { value_col: usize, flow: bool },
    BlockSeq { item_indent: usize, items: Vec<usize> },
    BlockScalar { content_lines: Vec<usize> },
}

#[derive(Debug, Clone)]
struct AgeField {
    key_line: usize,
    key_col: usize,
    kind: AgeValueKind,
    span_end: usize,
    recipients: Vec<String>,
}

fn next_significant_line(lines: &[String], start: usize, end: usize) -> Option<usize> {
    (start..end).find(|i| !strip_yaml_comment(&lines[*i]).trim().is_empty())
}

fn parse_age_field(
    lines: &[String],
    key_line: usize,
    section_end: usize,
    anchors: &AnchorMap,
) -> AgeField {
    let line = &lines[key_line];
    let parsed = parse_age_key_line(line).expect("caller verified age key");
    let code_end = strip_yaml_comment(line).len();
    let after_colon = &line[parsed.colon_col + 1..code_end];
    let ws = after_colon.len() - after_colon.trim_start().len();
    let value_col = parsed.colon_col + 1 + ws;
    let value_code = &line[value_col..code_end];
    let value_trim = value_code.trim();
    let key_indent = indent_of(line);

    if value_trim.is_empty() {
        if let Some(next) = next_significant_line(lines, key_line + 1, section_end) {
            let next_indent = indent_of(&lines[next]);
            let next_code = strip_yaml_comment(&lines[next]);
            let next_trim = next_code.trim_start();
            if next_indent > key_indent && next_trim.starts_with('-') {
                let item_indent = next_indent;
                let mut items = Vec::new();
                let mut span_end = section_end;
                let mut j = next;
                while j < section_end {
                    let c = strip_yaml_comment(&lines[j]);
                    if c.trim().is_empty() {
                        j += 1;
                        continue;
                    }
                    let ind = indent_of(&lines[j]);
                    if ind < item_indent {
                        span_end = j;
                        break;
                    }
                    let t = c.trim_start();
                    if ind == item_indent && t.starts_with('-') {
                        items.push(j);
                        j += 1;
                    } else if ind > item_indent {
                        j += 1;
                    } else {
                        span_end = j;
                        break;
                    }
                }
                let mut refs = Vec::new();
                for item in &items {
                    let item_line = &lines[*item];
                    let c = strip_yaml_comment(item_line);
                    let ind = indent_of(item_line);
                    let t = &c[ind..];
                    let rest = t.strip_prefix('-').unwrap_or(t);
                    refs.extend(recipient_refs_in_text(rest));
                }
                let recipients = resolve_ref_list(&refs, anchors);
                return AgeField {
                    key_line,
                    key_col: parsed.key_col,
                    kind: AgeValueKind::BlockSeq { item_indent, items },
                    span_end,
                    recipients,
                };
            }
        }
        return AgeField {
            key_line,
            key_col: parsed.key_col,
            kind: AgeValueKind::Inline {
                value_col,
                flow: false,
            },
            span_end: key_line + 1,
            recipients: Vec::new(),
        };
    }

    let after_anchor = skip_leading_anchors(value_trim);
    if let Some(token) = after_anchor.split_whitespace().next() {
        if is_block_scalar_indicator(token) {
            let mut content_lines = Vec::new();
            let mut span_end = section_end;
            let mut j = key_line + 1;
            while j < section_end {
                let l = &lines[j];
                if l.trim().is_empty() {
                    j += 1;
                    continue;
                }
                let ind = indent_of(l);
                if ind <= key_indent {
                    span_end = j;
                    break;
                }
                content_lines.push(j);
                j += 1;
            }
            let mut refs = Vec::new();
            for content_line in &content_lines {
                refs.extend(recipient_refs_in_text(&lines[*content_line]));
            }
            let recipients = resolve_ref_list(&refs, anchors);
            return AgeField {
                key_line,
                key_col: parsed.key_col,
                kind: AgeValueKind::BlockScalar { content_lines },
                span_end,
                recipients,
            };
        }
    }

    let flow = after_anchor.starts_with('[');
    let refs = recipient_refs_in_text(value_code);
    let recipients = resolve_ref_list(&refs, anchors);
    AgeField {
        key_line,
        key_col: parsed.key_col,
        kind: AgeValueKind::Inline { value_col, flow },
        span_end: key_line + 1,
        recipients,
    }
}

fn parse_age_fields_with_anchors(lines: &[String]) -> (Vec<AgeField>, AnchorMap) {
    let anchors = collect_anchors(lines);
    let Ok(CreationRulesLayout::Block { start, end }) = creation_rules_layout(lines) else {
        return (Vec::new(), anchors);
    };
    let mut fields = Vec::new();
    let mut i = start + 1;
    while i < end {
        if parse_age_key_line(&lines[i]).is_some() {
            let field = parse_age_field(lines, i, end, &anchors);
            let next = field.span_end.max(i + 1);
            fields.push(field);
            i = next;
        } else {
            i += 1;
        }
    }
    (fields, anchors)
}

fn parse_age_fields(lines: &[String]) -> Vec<AgeField> {
    parse_age_fields_with_anchors(lines).0
}

fn validate_top_level_unique_keys(lines: &[String]) -> Result<()> {
    let mut seen: Vec<String> = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        let Some(key) = top_level_mapping_key(line) else {
            continue;
        };
        if seen.iter().any(|item| item == &key) {
            bail!(
                "invalid .sops.yaml: duplicate top-level key {key:?} at line {}",
                i + 1
            );
        }
        seen.push(key);
    }
    Ok(())
}

fn validate_editable_creation_rules(lines: &[String], fields: &[AgeField]) -> Result<()> {
    match creation_rules_layout(lines)? {
        CreationRulesLayout::InlineFlow { line } => {
            bail!(
                "unsupported inline creation_rules mapping in .sops.yaml at line {}; convert creation_rules to block YAML first",
                line + 1
            );
        }
        CreationRulesLayout::Missing | CreationRulesLayout::EmptyFlow { .. } => {
            if fields.is_empty() {
                Ok(())
            } else {
                bail!("invalid .sops.yaml: age field found outside a parsed creation_rules block");
            }
        }
        CreationRulesLayout::Block { start, end } => {
            let entries = creation_rule_entries(lines, start, end)?;
            for entry in &entries {
                if entry.flow_form {
                    bail!(
                        "unsupported flow-style creation_rules entry at line {}; convert it to block YAML first",
                        entry.start + 1
                    );
                }
                let entry_fields: Vec<&AgeField> = fields
                    .iter()
                    .filter(|field| {
                        field.key_line >= entry.start && field.key_line < entry.end
                    })
                    .collect();
                if entry_fields.is_empty() {
                    bail!(
                        "unsupported creation_rules entry at line {}: no block age field could be parsed; convert flow or nested rule entries to block YAML first",
                        entry.start + 1
                    );
                }
            }
            for field in fields {
                if !entries
                    .iter()
                    .any(|entry| field.key_line >= entry.start && field.key_line < entry.end)
                {
                    bail!(
                        "unsupported age field at line {}: it is not inside a parsed creation rule",
                        field.key_line + 1
                    );
                }
            }
            Ok(())
        }
    }
}

fn validate_creation_rule_recipient_coverage(lines: &[String], recipient: &str) -> Result<()> {
    let fields = parse_age_fields(lines);
    validate_editable_creation_rules(lines, &fields)?;
    let CreationRulesLayout::Block { start, end } = creation_rules_layout(lines)? else {
        bail!("creation_rules is not a block sequence after editing .sops.yaml");
    };
    let entries = creation_rule_entries(lines, start, end)?;
    if entries.is_empty() {
        bail!("creation_rules has no rule entries after editing .sops.yaml");
    }
    for entry in entries {
        let entry_fields: Vec<&AgeField> = fields
            .iter()
            .filter(|field| field.key_line >= entry.start && field.key_line < entry.end)
            .collect();
        if entry_fields.is_empty() {
            bail!(
                "creation rule at line {} has no parsed age field",
                entry.start + 1
            );
        }
        for field in entry_fields {
            if !field.recipients.iter().any(|item| item == recipient) {
                bail!(
                    "creation rule at line {} still lacks age recipient {recipient} after update",
                    entry.start + 1
                );
            }
        }
    }
    Ok(())
}

fn validate_sops_yaml_structure(text: &str) -> Result<()> {
    let lines: Vec<String> = text.lines().map(str::to_string).collect();
    validate_top_level_unique_keys(&lines)?;
    match creation_rules_layout(&lines)? {
        CreationRulesLayout::Missing => {
            bail!("invalid .sops.yaml: missing top-level creation_rules key");
        }
        CreationRulesLayout::InlineFlow { line } => {
            bail!(
                "unsupported inline creation_rules mapping in .sops.yaml at line {}; convert creation_rules to block YAML first",
                line + 1
            );
        }
        CreationRulesLayout::Block { .. } | CreationRulesLayout::EmptyFlow { .. } => {}
    }
    let fields = parse_age_fields(&lines);
    validate_editable_creation_rules(&lines, &fields)?;
    Ok(())
}

pub fn extract_age_recipients(text: &str) -> Vec<String> {
    let lines: Vec<String> = text.lines().map(str::to_string).collect();
    let mut recipients = Vec::new();
    for field in parse_age_fields(&lines) {
        for recipient in field.recipients {
            if !recipients.iter().any(|item| item == &recipient) {
                recipients.push(recipient);
            }
        }
    }
    recipients
}

fn default_sops_config(recipient: &str) -> String {
    format!("creation_rules:\n  - path_regex: secrets/.*\\.yaml$\n    age: {recipient}\n")
}

fn finish_edited_lines(original: &str, lines: &[String]) -> String {
    let mut result = lines.join("\n");
    if !result.is_empty() || original.ends_with('\n') {
        result.push('\n');
    }
    result
}

fn alias_target_is_sequence(lines: &[String], trimmed_val: &str) -> bool {
    let rest = trimmed_val.trim_start_matches('*').trim_start();
    let name: String = rest
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .collect();
    if name.is_empty() {
        return true;
    }
    for (idx, line) in lines.iter().enumerate() {
        let code = strip_yaml_comment(line);
        for (found, after) in anchor_defs(&code) {
            if found != name {
                continue;
            }
            let tail = code[after..].trim();
            if tail.starts_with('[') {
                return true;
            }
            if !tail.is_empty() {
                return false;
            }
            let base_indent = indent_of(line);
            for next in &lines[idx + 1..] {
                let next_code = strip_yaml_comment(next);
                if next_code.trim().is_empty() {
                    continue;
                }
                if indent_of(next) > base_indent {
                    return next_code.trim_start().starts_with('-');
                }
                break;
            }
            return false;
        }
    }
    false
}

fn age_anchor_prefix(line: &str, _key_col: usize) -> String {
    let Some(parsed) = parse_age_key_line(line) else {
        return String::new();
    };
    let code_end = strip_yaml_comment(line).len();
    if parsed.colon_col + 1 > code_end {
        return String::new();
    }
    let after_colon = &line[parsed.colon_col + 1..code_end];
    let ws = after_colon.len() - after_colon.trim_start().len();
    let value_col = parsed.colon_col + 1 + ws;
    if value_col > code_end {
        return String::new();
    }
    let trimmed = line[value_col..code_end].trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let after_anchor = skip_leading_anchors(trimmed);
    let consumed = trimmed.len().saturating_sub(after_anchor.len());
    if consumed == 0 {
        return String::new();
    }
    trimmed[..consumed].trim_end().to_string()
}

fn empty_age_line(line: &str, key_col: usize) -> String {
    let comment_idx = strip_yaml_comment(line).len();
    let suffix = &line[comment_idx..];
    let prefix = &line[..key_col];
    let anchor = age_anchor_prefix(line, key_col);
    let value = if anchor.is_empty() {
        "[]".to_string()
    } else {
        format!("{anchor} []")
    };
    if suffix.trim().is_empty() {
        format!("{prefix}age: {value}")
    } else {
        format!("{prefix}age: {value} {}", suffix.trim_start())
    }
}

fn add_to_flow_value(raw: &str, recipient: &str) -> String {
    let anchor_end = leading_anchor_prefix_len(raw);
    let after = &raw[anchor_end..];
    let Some(open_rel) = after.find('[') else {
        if raw.trim_end().ends_with(',') {
            return format!("{raw}{recipient}");
        }
        return format!("{raw},{recipient}");
    };
    let open = anchor_end + open_rel;
    let Some(close_rel) = raw[open..].rfind(']') else {
        return format!("{raw},{recipient}");
    };
    let close = open + close_rel;
    let inner = &raw[open + 1..close];
    let new_inner = if inner.trim().is_empty() {
        recipient.to_string()
    } else {
        let trimmed_end = inner.trim_end();
        let trailing = &inner[trimmed_end.len()..];
        if trimmed_end.ends_with(',') {
            format!("{trimmed_end} {recipient}{trailing}")
        } else {
            format!("{trimmed_end}, {recipient}{trailing}")
        }
    };
    format!("{}{}{}", &raw[..open + 1], new_inner, &raw[close..])
}

fn add_recipient_to_field(lines: &mut Vec<String>, field: &AgeField, recipient: &str) {
    match &field.kind {
        AgeValueKind::Inline { value_col, flow } => {
            let line = lines[field.key_line].clone();
            let code_end = strip_yaml_comment(&line).len();
            let code = &line[..code_end];
            let suffix = &line[code_end..];
            let val = &code[*value_col..];
            let val_trim = val.trim_end();
            let trailing = &val[val_trim.len()..];
            let trimmed_val = val_trim.trim();
            let new_val = if *flow {
                add_to_flow_value(val_trim, recipient)
            } else if trimmed_val.is_empty() {
                recipient.to_string()
            } else if trimmed_val.starts_with('*') {
                if alias_target_is_sequence(lines, trimmed_val) {
                    let mut list = field.recipients.clone();
                    if !list.iter().any(|item| item == recipient) {
                        list.push(recipient.to_string());
                    }
                    if list.is_empty() {
                        recipient.to_string()
                    } else {
                        format!("[{}]", list.join(", "))
                    }
                } else {
                    format!("[{trimmed_val}, {recipient}]")
                }
            } else if trimmed_val.starts_with('"')
                || trimmed_val.starts_with('\'')
            {
                format!("[{trimmed_val}, {recipient}]")
            } else if trimmed_val.ends_with(',') {
                format!("{trimmed_val}{recipient}")
            } else {
                format!("{trimmed_val},{recipient}")
            };
            lines[field.key_line] =
                format!("{}{}{}{}", &code[..*value_col], new_val, trailing, suffix);
        }
        AgeValueKind::BlockSeq { item_indent, items } => {
            let insert_at = items
                .last()
                .map(|index| index + 1)
                .unwrap_or(field.key_line + 1);
            let new_line = format!("{}- {}", " ".repeat(*item_indent), recipient);
            lines.insert(insert_at, new_line);
        }
        AgeValueKind::BlockScalar {
            content_lines, ..
        } => {
            let mut new_recipients = field.recipients.clone();
            if !new_recipients.iter().any(|item| item == recipient) {
                new_recipients.push(recipient.to_string());
            }
            let key_line = lines[field.key_line].clone();
            for index in content_lines.iter().rev() {
                lines.remove(*index);
            }
            lines[field.key_line] =
                age_flow_list_line(&key_line, field.key_col, &new_recipients);
        }
    }
}

fn age_flow_list_line(line: &str, key_col: usize, recipients: &[String]) -> String {
    let comment_idx = strip_yaml_comment(line).len();
    let suffix = &line[comment_idx..];
    let prefix = &line[..key_col];
    let anchor = age_anchor_prefix(line, key_col);
    let list = format!("[{}]", recipients.join(", "));
    let value = if anchor.is_empty() {
        list
    } else {
        format!("{anchor} {list}")
    };
    if suffix.trim().is_empty() {
        format!("{prefix}age: {value}")
    } else {
        format!("{prefix}age: {value} {}", suffix.trim_start())
    }
}

fn insert_new_creation_rule(lines: &mut Vec<String>, recipient: &str) -> Result<()> {
    let new_rule_for_indent = |item_indent: usize| -> Vec<String> {
        vec![
            format!(
                "{}- path_regex: secrets/.*\\.yaml$",
                " ".repeat(item_indent)
            ),
            format!("{}age: {recipient}", " ".repeat(item_indent + 2)),
        ]
    };
    match creation_rules_layout(lines)? {
        CreationRulesLayout::Missing => {
            lines.push("creation_rules:".to_string());
            lines.extend(new_rule_for_indent(2));
        }
        CreationRulesLayout::Block { start, end } => {
            let mut insert_at = end;
            while insert_at > start + 1 && lines[insert_at - 1].trim().is_empty() {
                insert_at -= 1;
            }
            let item_indent = (start + 1..end)
                .find_map(|i| {
                    let code = strip_yaml_comment(&lines[i]);
                    let trimmed = code.trim_start();
                    if trimmed.starts_with('-') {
                        Some(indent_of(&lines[i]))
                    } else {
                        None
                    }
                })
                .unwrap_or(2);
            for (offset, line) in new_rule_for_indent(item_indent).into_iter().enumerate() {
                lines.insert(insert_at + offset, line);
            }
        }
        CreationRulesLayout::EmptyFlow { line } => {
            let raw = lines[line].clone();
            let comment_idx = strip_yaml_comment(&raw).len();
            let suffix = &raw[comment_idx..];
            lines[line] = if suffix.trim().is_empty() {
                "creation_rules:".to_string()
            } else {
                format!("creation_rules: {}", suffix.trim_start())
            };
            for (offset, rule_line) in new_rule_for_indent(2).into_iter().enumerate() {
                lines.insert(line + 1 + offset, rule_line);
            }
        }
        CreationRulesLayout::InlineFlow { line } => {
            bail!(
                "unsupported inline creation_rules mapping in .sops.yaml at line {}; convert creation_rules to block YAML first",
                line + 1
            );
        }
    }
    Ok(())
}

/// Add an age recipient to .sops.yaml creation rules, returning an error for
/// unsupported layouts or unsafe edits.
fn ensure_age_recipient_checked(text: &str, recipient: &str) -> Result<String> {
    if text.trim().is_empty() {
        return Ok(default_sops_config(recipient));
    }
    let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
    validate_top_level_unique_keys(&lines)?;
    let fields = parse_age_fields(&lines);
    validate_editable_creation_rules(&lines, &fields)?;
    if !fields.is_empty()
        && fields
            .iter()
            .all(|field| field.recipients.iter().any(|item| item == recipient))
    {
        validate_sops_yaml_structure(text)?;
        return Ok(text.to_string());
    }
    let result = if fields.is_empty() {
        insert_new_creation_rule(&mut lines, recipient)?;
        finish_edited_lines(text, &lines)
    } else {
        let mut iterations = 0usize;
        loop {
            let current_fields = parse_age_fields(&lines);
            validate_editable_creation_rules(&lines, &current_fields)?;
            let missing: Vec<AgeField> = current_fields
                .iter()
                .filter(|field| !field.recipients.iter().any(|item| item == recipient))
                .cloned()
                .collect();
            if missing.is_empty() {
                break;
            }
            let field = missing[0].clone();
            let before = lines.join("\n");
            add_recipient_to_field(&mut lines, &field, recipient);
            if lines.join("\n") == before {
                bail!("failed to add age recipient {recipient} to .sops.yaml");
            }
            iterations += 1;
            if iterations > 64 {
                bail!("failed to converge while adding age recipient {recipient} to .sops.yaml");
            }
        }
        finish_edited_lines(text, &lines)
    };
    validate_sops_yaml_structure(&result)?;
    let after_lines: Vec<String> = result.lines().map(str::to_string).collect();
    validate_creation_rule_recipient_coverage(&after_lines, recipient)?;
    Ok(result)
}

/// Add an age recipient to .sops.yaml creation rules while preserving existing
/// comments, anchors, formatting, and other recipients. Returns the original
/// text unchanged when the layout cannot be safely edited.
#[allow(dead_code)]
pub fn ensure_age_recipient(text: &str, recipient: &str) -> String {
    ensure_age_recipient_checked(text, recipient).unwrap_or_else(|_| text.to_string())
}

fn remove_tokens(text: &str, recipient: &str, anchors: &AnchorMap) -> String {
    let spans = scan_ref_spans(text);
    let mut ranges = Vec::new();
    for span in spans {
        let resolved = resolve_ref_list(std::slice::from_ref(&span.reference), anchors);
        if !resolved.is_empty() && resolved.iter().all(|item| item == recipient) {
            ranges.push((span.start, span.end));
        }
    }
    if ranges.is_empty() {
        return text.to_string();
    }
    let mut out = String::new();
    let mut last = 0;
    for (start, end) in ranges {
        if start > last {
            out.push_str(&text[last..start]);
        }
        out.push(' ');
        last = end;
    }
    out.push_str(&text[last..]);
    let collapsed = out.split_whitespace().collect::<Vec<_>>().join(" ");
    collapsed
        .trim_matches(|c: char| c == ',' || c.is_whitespace())
        .to_string()
}

fn segment_has_recipient(segment: &str, recipient: &str, anchors: &AnchorMap) -> bool {
    let refs = recipient_refs_in_text(segment);
    let resolved = resolve_ref_list(&refs, anchors);
    resolved.iter().any(|item| item == recipient)
}

fn segment_only_recipient(segment: &str, recipient: &str, anchors: &AnchorMap) -> bool {
    let refs = recipient_refs_in_text(segment);
    let resolved = resolve_ref_list(&refs, anchors);
    !resolved.is_empty() && resolved.iter().all(|item| item == recipient)
}

fn remove_from_flow_value(raw: &str, recipient: &str, anchors: &AnchorMap) -> (String, bool) {
    let anchor_end = leading_anchor_prefix_len(raw);
    let after = &raw[anchor_end..];
    let Some(open_rel) = after.find('[') else {
        return (raw.to_string(), false);
    };
    let open = anchor_end + open_rel;
    let Some(close_rel) = raw[open..].find(']') else {
        return (raw.to_string(), false);
    };
    let close = open + close_rel;
    let inner = &raw[open + 1..close];
    let separator = if inner.contains(", ") { ", " } else { "," };
    let mut kept = Vec::new();
    let mut changed = false;
    for part in inner.split(',') {
        let trimmed = part.trim();
        if trimmed.is_empty() {
            continue;
        }
        if segment_has_recipient(trimmed, recipient, anchors) {
            changed = true;
            if segment_only_recipient(trimmed, recipient, anchors) {
                continue;
            }
            let new_part = remove_tokens(trimmed, recipient, anchors);
            if !new_part.trim().is_empty() {
                kept.push(new_part.trim().to_string());
            }
        } else {
            kept.push(trimmed.to_string());
        }
    }
    if !changed {
        return (raw.to_string(), false);
    }
    let new_inner = kept.join(separator);
    let new_raw = format!("{}{}{}", &raw[..open + 1], new_inner, &raw[close..]);
    (new_raw, true)
}

fn remove_from_scalar_value(raw: &str, recipient: &str, anchors: &AnchorMap) -> (String, bool) {
    if raw.trim().is_empty() {
        return (raw.to_string(), false);
    }
    if raw.contains(',') {
        let separator = if raw.contains(", ") { ", " } else { "," };
        let mut kept = Vec::new();
        let mut changed = false;
        for part in raw.split(',') {
            let trimmed = part.trim();
            if trimmed.is_empty() {
                continue;
            }
            if segment_has_recipient(trimmed, recipient, anchors) {
                changed = true;
                if segment_only_recipient(trimmed, recipient, anchors) {
                    continue;
                }
                let new_part = remove_tokens(trimmed, recipient, anchors);
                if !new_part.trim().is_empty() {
                    kept.push(new_part.trim().to_string());
                }
            } else {
                kept.push(trimmed.to_string());
            }
        }
        if !changed {
            return (raw.to_string(), false);
        }
        return (kept.join(separator), true);
    }
    if !segment_has_recipient(raw, recipient, anchors) {
        return (raw.to_string(), false);
    }
    let new_raw = remove_tokens(raw, recipient, anchors);
    (new_raw, true)
}

fn line_has_only_removed_refs(text: &str, anchors: &AnchorMap) -> bool {
    let refs = recipient_refs_in_text(text);
    resolve_ref_list(&refs, anchors).is_empty()
}

fn remove_recipient_from_field(
    lines: &mut Vec<String>,
    field: &AgeField,
    recipient: &str,
    anchors: &AnchorMap,
) {
    match &field.kind {
        AgeValueKind::Inline { value_col, flow } => {
            let line = lines[field.key_line].clone();
            let code_end = strip_yaml_comment(&line).len();
            let code = &line[..code_end];
            let suffix = &line[code_end..];
            let val = &code[*value_col..];
            let val_trim = val.trim_end();
            let trailing = &val[val_trim.len()..];
            let (new_val, changed) = if *flow {
                remove_from_flow_value(val_trim, recipient, anchors)
            } else {
                remove_from_scalar_value(val_trim, recipient, anchors)
            };
            if !changed {
                return;
            }
            if new_val.trim().is_empty() || line_has_only_removed_refs(&new_val, anchors) {
                lines[field.key_line] = empty_age_line(&line, field.key_col);
            } else {
                lines[field.key_line] =
                    format!("{}{}{}{}", &code[..*value_col], new_val, trailing, suffix);
            }
        }
        AgeValueKind::BlockSeq { items, .. } => {
            let mut remaining_items = 0usize;
            for item in items.iter().rev() {
                let line = lines[*item].clone();
                let code_end = strip_yaml_comment(&line).len();
                let code = &line[..code_end];
                let comment = &line[code_end..];
                let ind = indent_of(&line);
                let Some(dash_rel) = code[ind..].find('-') else {
                    remaining_items += 1;
                    continue;
                };
                let after_dash_start = ind + dash_rel + 1;
                let after_dash = &code[after_dash_start..];
                if !segment_has_recipient(after_dash, recipient, anchors) {
                    remaining_items += 1;
                    continue;
                }
                let new_after = remove_tokens(after_dash, recipient, anchors);
                if new_after.trim().is_empty()
                    || line_has_only_removed_refs(&new_after, anchors)
                {
                    lines.remove(*item);
                } else {
                    let leading_ws = &after_dash[..after_dash.len() - after_dash.trim_start().len()];
                    let mut new_line = format!(
                        "{}{}{}",
                        &line[..after_dash_start],
                        leading_ws,
                        new_after.trim()
                    );
                    if !comment.trim().is_empty() {
                        new_line.push(' ');
                        new_line.push_str(comment.trim_start());
                    }
                    lines[*item] = new_line;
                    remaining_items += 1;
                }
            }
            if remaining_items == 0 {
                let key_line = lines[field.key_line].clone();
                lines[field.key_line] = empty_age_line(&key_line, field.key_col);
            }
        }
        AgeValueKind::BlockScalar { content_lines, .. } => {
            let remaining: Vec<String> = field
                .recipients
                .iter()
                .filter(|item| *item != recipient)
                .cloned()
                .collect();
            let key_line = lines[field.key_line].clone();
            for content_line in content_lines.iter().rev() {
                lines.remove(*content_line);
            }
            lines[field.key_line] = if remaining.is_empty() {
                empty_age_line(&key_line, field.key_col)
            } else {
                age_flow_list_line(&key_line, field.key_col, &remaining)
            };
        }
    }
}

/// Remove one recipient from .sops.yaml creation rules without touching other
/// recipients, comments, or anchors. Refuses to leave no age recipients.
pub fn remove_age_recipient(text: &str, recipient: &str) -> Result<String> {
    let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
    validate_top_level_unique_keys(&lines)?;
    let (fields, _) = parse_age_fields_with_anchors(&lines);
    validate_editable_creation_rules(&lines, &fields)?;
    if !fields
        .iter()
        .any(|field| field.recipients.iter().any(|item| item == recipient))
    {
        bail!("age recipient {recipient} not present in .sops.yaml");
    }
    let mut iterations = 0usize;
    loop {
        let (current_fields, current_anchors) = parse_age_fields_with_anchors(&lines);
        validate_editable_creation_rules(&lines, &current_fields)?;
        let Some(field) = current_fields
            .iter()
            .find(|field| field.recipients.iter().any(|item| item == recipient))
            .cloned()
        else {
            break;
        };
        let before = lines.join("\n");
        remove_recipient_from_field(&mut lines, &field, recipient, &current_anchors);
        if lines.join("\n") == before {
            bail!(
                "cannot remove age recipient {recipient} from .sops.yaml: it is still referenced through a shared anchor or unsupported structure; update .sops.yaml manually"
            );
        }
        iterations += 1;
        if iterations > 64 {
            bail!("failed to converge while removing age recipient {recipient} from .sops.yaml");
        }
    }
    let result = finish_edited_lines(text, &lines);
    let remaining = extract_age_recipients(&result);
    if remaining.iter().any(|item| item == recipient) {
        bail!(
            "cannot remove age recipient {recipient} from .sops.yaml: it is still referenced through a shared anchor or unsupported structure; update .sops.yaml manually"
        );
    }
    if remaining.is_empty() {
        bail!("refusing to remove last age recipient from .sops.yaml");
    }
    validate_sops_yaml_structure(&result)?;
    Ok(result)
}

fn age_public_key_from_file(path: &Path) -> Option<String> {
    let text = fs::read_to_string(path).ok()?;
    for line in text.lines() {
        if line.contains("public key:") {
            if let Some(key) = age_tokens_in_text(line).into_iter().next() {
                return Some(key);
            }
        }
    }
    None
}

fn derive_age_public_key(ctx: &SecretsContext, path: &Path) -> Result<String> {
    if !path.is_file() {
        bail!("host age key {} does not exist", path.display());
    }
    if let Some(key) = age_public_key_from_file(path) {
        return Ok(key);
    }
    if ctx.find_program("age-keygen").is_none() {
        bail!(
            "age-keygen not found in PATH; install age to derive the host public key from {}",
            path.display()
        );
    }
    let output = ctx
        .command("age-keygen")
        .arg("-y")
        .arg(path)
        .output()
        .context("running age-keygen -y")?;
    if !output.status.success() {
        bail!(
            "age-keygen -y failed: {}",
            util::summarize_output(&output.stderr, &output.stdout)
        );
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let key = stdout.trim();
    if !is_age_recipient(key) {
        bail!("age-keygen -y did not return a valid age recipient");
    }
    Ok(key.to_string())
}

fn generate_age_key(ctx: &SecretsContext, path: &Path) -> Result<String> {
    if ctx.find_program("age-keygen").is_none() {
        bail!("age-keygen not found in PATH; install age to generate the host age key");
    }
    if let Some(parent) = path.parent() {
        util::create_private_dir(parent)?;
    }
    let output = ctx
        .command("age-keygen")
        .arg("-o")
        .arg(path)
        .output()
        .context("running age-keygen")?;
    if !output.status.success() {
        let _ = fs::remove_file(path);
        bail!(
            "age-keygen failed: {}",
            util::summarize_output(&output.stderr, &output.stdout)
        );
    }
    util::set_private_permissions(path)?;
    derive_age_public_key(ctx, path)
}

fn resolve_recipient(ctx: &SecretsContext, argument: &str) -> Result<(String, String)> {
    let value = argument.trim();
    if is_age_recipient(value) {
        return Ok(("recipient".to_string(), value.to_string()));
    }
    config::validate_host_name(value)
        .with_context(|| format!("invalid host or age recipient {argument:?}"))?;
    let secrets_dir = ctx.state_dir.join("secrets");
    let mut candidates = vec![
        secrets_dir.join(format!("{value}.age.key")),
        secrets_dir.join(format!("{value}.key")),
    ];
    let is_local_host = config::resolve_host_name()
        .map(|host| host == value)
        .unwrap_or(false);
    if is_local_host {
        candidates.push(ctx.age_key());
    }
    let key_path = candidates
        .iter()
        .find(|path| path.is_file())
        .ok_or_else(|| {
            let searched = candidates
                .iter()
                .map(|path| path.display().to_string())
                .collect::<Vec<_>>()
                .join(", ");
            anyhow!(
                "no age key found for host {value:?}; searched {searched}; pass an age1... recipient directly or create {}",
                candidates[0].display()
            )
        })?;
    let public = derive_age_public_key(ctx, key_path)?;
    Ok((value.to_string(), public))
}

fn require_program(ctx: &SecretsContext, name: &str, reason: &str) -> Result<()> {
    if ctx.find_program(name).is_none() {
        bail!("{name} not found in PATH; {reason}");
    }
    Ok(())
}

fn with_updated_sops_config<T>(
    sops_config: &Path,
    original: &str,
    updated: &str,
    operation: impl FnOnce() -> Result<T>,
) -> Result<T> {
    let existed = sops_config.is_file();
    let changed = !existed || updated != original;
    if changed {
        util::write_replaced(sops_config, updated)?;
    }
    match operation() {
        Ok(value) => Ok(value),
        Err(err) => {
            if changed {
                if existed {
                    let _ = util::write_replaced(sops_config, original);
                } else {
                    let _ = fs::remove_file(sops_config);
                }
            }
            Err(err)
        }
    }
}

fn run_sops_updatekeys(
    ctx: &SecretsContext,
    sops_config: &Path,
    secrets_file: &Path,
) -> Result<()> {
    let output = ctx
        .sops_command()
        .arg("--config")
        .arg(sops_config)
        .arg("updatekeys")
        .arg("--yes")
        .arg(secrets_file)
        .output()
        .context("running sops updatekeys")?;
    if !output.status.success() {
        bail!(
            "sops updatekeys failed: {}",
            util::summarize_output(&output.stderr, &output.stdout)
        );
    }
    Ok(())
}

#[derive(Debug, Serialize)]
struct InitReport {
    ok: bool,
    command: &'static str,
    dry_run: bool,
    changed: bool,
    root: String,
    sops_config: String,
    secrets_file: String,
    age_key: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    age_public_key: Option<String>,
    actions: Vec<String>,
    message: String,
}

pub fn init(json: bool, yes: bool, dry_run: bool) -> Result<()> {
    let ctx = SecretsContext::current();
    let report = init_inner(&ctx, json, yes, dry_run)?;
    if json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        println!("{}", report.message);
        for action in &report.actions {
            println!("  - {action}");
        }
    }
    Ok(())
}

fn init_inner(ctx: &SecretsContext, json: bool, yes: bool, dry_run: bool) -> Result<InitReport> {
    if !ctx.root.is_dir() {
        bail!(
            "config root {} does not exist; set ANIX_CONFIG_DIR or run anix install first",
            ctx.root.display()
        );
    }
    let sops_config = ctx.sops_config();
    let secrets_file = ctx.secrets_file();
    let age_key = ctx.age_key();
    let mut actions = Vec::new();
    let mut changed = false;

    util::prompt_if_interactive("initialize the secrets store", json, yes, dry_run)?;

    let existing_key_public = if age_key.is_file() {
        age_public_key_from_file(&age_key)
    } else {
        None
    };

    if dry_run {
        if age_key.is_file() {
            actions.push(format!("use existing host age key {}", age_key.display()));
        } else {
            actions.push(format!("run age-keygen -o {}", age_key.display()));
            changed = true;
        }
        let existing_config = fs::read_to_string(&sops_config).unwrap_or_default();
        let recipient_present = existing_key_public.as_ref().map(|key| {
            extract_age_recipients(&existing_config)
                .iter()
                .any(|r| r == key)
        });
        let host_needs_recipient =
            existing_key_public.is_none() || recipient_present == Some(false);
        if !sops_config.exists() {
            actions.push(format!(
                "create {} with a creation rule for the host age recipient",
                sops_config.display()
            ));
            changed = true;
        } else if host_needs_recipient {
            if existing_key_public.is_none() {
                actions.push(format!(
                    "add new host age recipient to {}",
                    sops_config.display()
                ));
            } else {
                actions.push(format!(
                    "add host age recipient to {}",
                    sops_config.display()
                ));
            }
            changed = true;
        } else {
            actions.push(format!("preserve {}", sops_config.display()));
        }
        if secrets_file.exists()
            && (!sops_config.exists() || host_needs_recipient)
        {
            actions.push(format!(
                "run sops --config {} updatekeys --yes {}",
                sops_config.display(),
                secrets_file.display()
            ));
        }
        if !secrets_file.exists() {
            actions.push(format!(
                "encrypt an empty secrets document into {} with sops",
                secrets_file.display()
            ));
            changed = true;
        } else {
            let content = fs::read_to_string(&secrets_file).unwrap_or_default();
            if !util::looks_sops_encrypted(&content) {
                bail!(
                    "existing secrets file {} does not look sops-encrypted; refusing to continue",
                    secrets_file.display()
                );
            }
            actions.push(format!(
                "preserve existing encrypted {}",
                secrets_file.display()
            ));
        }
        let message = if changed {
            "dry-run: would initialize the anix secrets store".to_string()
        } else {
            "dry-run: secrets store already initialized".to_string()
        };
        return Ok(InitReport {
            ok: true,
            command: "secrets init",
            dry_run: true,
            changed,
            root: ctx.root.display().to_string(),
            sops_config: sops_config.display().to_string(),
            secrets_file: secrets_file.display().to_string(),
            age_key: age_key.display().to_string(),
            age_public_key: existing_key_public,
            actions,
            message,
        });
    }

    util::create_private_dir(&ctx.state_dir)?;
    util::create_private_dir(&ctx.state_dir.join("secrets"))?;

    let public_key = if age_key.is_file() {
        if util::is_private_file(&age_key) == Some(false) {
            util::set_private_permissions(&age_key)?;
            actions.push(format!(
                "tightened permissions on existing host age key {}",
                age_key.display()
            ));
        } else {
            actions.push(format!("use existing host age key {}", age_key.display()));
        }
        derive_age_public_key(ctx, &age_key)?
    } else {
        let key = generate_age_key(ctx, &age_key)?;
        actions.push(format!("generated host age key {}", age_key.display()));
        changed = true;
        key
    };

    util::create_private_dir(&ctx.secrets_dir())?;

    let sops_config_existed = sops_config.exists();
    let existing_config = fs::read_to_string(&sops_config).unwrap_or_default();
    let updated_config = ensure_age_recipient_checked(&existing_config, &public_key)
        .with_context(|| format!("updating {}", sops_config.display()))?;
    let config_changed = !sops_config_existed || updated_config != existing_config;

    if secrets_file.exists() {
        let content = fs::read_to_string(&secrets_file).unwrap_or_default();
        if !util::looks_sops_encrypted(&content) {
            bail!(
                "existing secrets file {} does not look sops-encrypted; refusing to overwrite",
                secrets_file.display()
            );
        }
        if config_changed {
            require_program(
                ctx,
                "sops",
                "install sops to update encrypted secrets recipients",
            )?;
            with_updated_sops_config(&sops_config, &existing_config, &updated_config, || {
                run_sops_updatekeys(ctx, &sops_config, &secrets_file)
            })?;
            if sops_config_existed {
                actions.push(format!(
                    "added host age recipient to {}",
                    sops_config.display()
                ));
            } else {
                actions.push(format!(
                    "created {} with host age recipient",
                    sops_config.display()
                ));
            }
            actions.push(format!(
                "updated encrypted secrets recipients in {}",
                secrets_file.display()
            ));
            changed = true;
        } else {
            actions.push(format!(
                "preserved {} with host age recipient",
                sops_config.display()
            ));
        }
        actions.push(format!(
            "preserved existing encrypted {}",
            secrets_file.display()
        ));
    } else {
        require_program(
            ctx,
            "sops",
            "install sops to create the encrypted secrets file",
        )?;
        let temp_name = format!(".secrets-init-{}.yaml", util::unique_suffix());
        let temp_path = ctx.secrets_dir().join(temp_name);
        with_updated_sops_config(&sops_config, &existing_config, &updated_config, || {
            util::write_private_new(&temp_path, b"{}\n")?;
            let output = ctx
                .sops_command()
                .arg("--config")
                .arg(&sops_config)
                .arg("--encrypt")
                .arg(&temp_path)
                .output();
            let _ = fs::remove_file(&temp_path);
            let output = output.context("running sops --encrypt")?;
            if !output.status.success() {
                bail!(
                    "sops --encrypt failed: {}",
                    util::summarize_output(&output.stderr, &output.stdout)
                );
            }
            if output.stdout.is_empty() {
                bail!("sops --encrypt returned empty output; refusing to write an empty encrypted secrets file");
            }
            util::write_private_new(&secrets_file, &output.stdout)
                .with_context(|| format!("writing {}", secrets_file.display()))?;
            Ok(())
        })?;
        if config_changed {
            if sops_config_existed {
                actions.push(format!(
                    "added host age recipient to {}",
                    sops_config.display()
                ));
            } else {
                actions.push(format!(
                    "created {} with host age recipient",
                    sops_config.display()
                ));
            }
        } else {
            actions.push(format!("preserved {}", sops_config.display()));
        }
        actions.push(format!(
            "created encrypted secrets file {}",
            secrets_file.display()
        ));
        changed = true;
    }

    let message = if changed {
        format!(
            "initialized secrets store for {} (sops config {}, encrypted {}, host key {})",
            ctx.root.display(),
            sops_config.display(),
            secrets_file.display(),
            age_key.display()
        )
    } else {
        format!(
            "secrets store already initialized at {}",
            ctx.root.display()
        )
    };
    Ok(InitReport {
        ok: true,
        command: "secrets init",
        dry_run: false,
        changed,
        root: ctx.root.display().to_string(),
        sops_config: sops_config.display().to_string(),
        secrets_file: secrets_file.display().to_string(),
        age_key: age_key.display().to_string(),
        age_public_key: Some(public_key),
        actions,
        message,
    })
}

#[derive(Debug, Serialize)]
struct EditReport {
    ok: bool,
    command: &'static str,
    dry_run: bool,
    changed: bool,
    secrets_file: String,
    actions: Vec<String>,
    message: String,
}

pub fn edit(json: bool, _yes: bool, dry_run: bool) -> Result<()> {
    let ctx = SecretsContext::current();
    if !ctx.root.is_dir() {
        bail!(
            "config root {} does not exist; set ANIX_CONFIG_DIR or run anix install first",
            ctx.root.display()
        );
    }
    let secrets_file = ctx.secrets_file();
    let sops_config = ctx.sops_config();
    if !sops_config.is_file() || !secrets_file.is_file() {
        bail!(
            "secrets store is not initialized under {}; run anix secrets init first",
            ctx.root.display()
        );
    }
    let content = fs::read_to_string(&secrets_file).unwrap_or_default();
    if !util::looks_sops_encrypted(&content) {
        bail!(
            "{} does not look sops-encrypted; refusing to edit",
            secrets_file.display()
        );
    }
    let planned = format!(
        "sops --config {} edit {}",
        util::render_command_arg(sops_config.as_os_str().to_string_lossy().as_ref()),
        util::render_command_arg(secrets_file.as_os_str().to_string_lossy().as_ref())
    );
    if dry_run {
        let report = EditReport {
            ok: true,
            command: "secrets edit",
            dry_run: true,
            changed: false,
            secrets_file: secrets_file.display().to_string(),
            actions: vec![format!("run {planned}")],
            message: "dry-run: would open encrypted secrets in sops".to_string(),
        };
        if json {
            println!("{}", serde_json::to_string_pretty(&report)?);
        } else {
            println!("{}", report.message);
            println!("  - run {planned}");
        }
        return Ok(());
    }
    if json {
        bail!("--json cannot run interactive sops edit; run without --json or use --dry-run");
    }
    require_program(&ctx, "sops", "install sops to edit host secrets")?;
    let status = ctx
        .sops_command()
        .arg("--config")
        .arg(&sops_config)
        .arg("edit")
        .arg(&secrets_file)
        .status()
        .context("running sops edit")?;
    if !status.success() {
        bail!("sops edit exited with status {status}");
    }
    let report = EditReport {
        ok: true,
        command: "secrets edit",
        dry_run: false,
        changed: true,
        secrets_file: secrets_file.display().to_string(),
        actions: vec!["sops edit completed".to_string()],
        message: format!("edited encrypted secrets {}", secrets_file.display()),
    };
    if json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    }
    Ok(())
}

#[derive(Debug, Serialize)]
struct RecipientReport {
    ok: bool,
    command: &'static str,
    dry_run: bool,
    changed: bool,
    host: String,
    recipient: String,
    sops_config: String,
    secrets_file: String,
    actions: Vec<String>,
    message: String,
}

pub fn add_host(host: &str, json: bool, yes: bool, dry_run: bool) -> Result<()> {
    let ctx = SecretsContext::current();
    let report = add_host_inner(&ctx, host, json, yes, dry_run)?;
    emit_recipient(&report, json);
    Ok(())
}

fn add_host_inner(
    ctx: &SecretsContext,
    host: &str,
    json: bool,
    yes: bool,
    dry_run: bool,
) -> Result<RecipientReport> {
    if !ctx.root.is_dir() {
        bail!(
            "config root {} does not exist; set ANIX_CONFIG_DIR or run anix install first",
            ctx.root.display()
        );
    }
    let sops_config = ctx.sops_config();
    if !sops_config.is_file() {
        bail!(
            "sops config {} does not exist; run anix secrets init first",
            sops_config.display()
        );
    }
    let (label, recipient) = resolve_recipient(ctx, host)?;
    let existing = fs::read_to_string(&sops_config)
        .with_context(|| format!("reading {}", sops_config.display()))?;
    let updated = ensure_age_recipient_checked(&existing, &recipient)
        .with_context(|| format!("updating {}", sops_config.display()))?;
    if updated == existing {
        return Ok(RecipientReport {
            ok: true,
            command: "secrets add-host",
            dry_run,
            changed: false,
            host: label,
            recipient,
            sops_config: sops_config.display().to_string(),
            secrets_file: ctx.secrets_file().display().to_string(),
            actions: Vec::new(),
            message: format!("age recipient already present in {}", sops_config.display()),
        });
    }
    let secrets_file = ctx.secrets_file();
    let has_secrets = secrets_file.is_file();
    if has_secrets {
        require_program(
            ctx,
            "sops",
            "install sops to update encrypted secrets recipients",
        )?;
    }
    util::prompt_if_interactive("add the age recipient to .sops.yaml", json, yes, dry_run)?;
    let mut actions = vec![format!(
        "add recipient {recipient} to {}",
        sops_config.display()
    )];
    let update_command = has_secrets.then(|| {
        format!(
            "sops --config {} updatekeys --yes {}",
            sops_config.display(),
            secrets_file.display()
        )
    });
    if let Some(command) = &update_command {
        actions.push(format!("run {command}"));
    }
    if dry_run {
        return Ok(RecipientReport {
            ok: true,
            command: "secrets add-host",
            dry_run: true,
            changed: true,
            host: label,
            recipient,
            sops_config: sops_config.display().to_string(),
            secrets_file: secrets_file.display().to_string(),
            actions,
            message: "dry-run: would register the age recipient".to_string(),
        });
    }
    with_updated_sops_config(&sops_config, &existing, &updated, || {
        if has_secrets {
            run_sops_updatekeys(ctx, &sops_config, &secrets_file)
        } else {
            Ok(())
        }
    })?;
    Ok(RecipientReport {
        ok: true,
        command: "secrets add-host",
        dry_run: false,
        changed: true,
        host: label,
        recipient,
        sops_config: sops_config.display().to_string(),
        secrets_file: secrets_file.display().to_string(),
        actions,
        message: format!("registered age recipient in {}", sops_config.display()),
    })
}

pub fn remove_host(host: &str, json: bool, yes: bool, dry_run: bool) -> Result<()> {
    let ctx = SecretsContext::current();
    let report = remove_host_inner(&ctx, host, json, yes, dry_run)?;
    emit_recipient(&report, json);
    Ok(())
}

fn remove_host_inner(
    ctx: &SecretsContext,
    host: &str,
    json: bool,
    yes: bool,
    dry_run: bool,
) -> Result<RecipientReport> {
    if !ctx.root.is_dir() {
        bail!(
            "config root {} does not exist; set ANIX_CONFIG_DIR or run anix install first",
            ctx.root.display()
        );
    }
    let sops_config = ctx.sops_config();
    if !sops_config.is_file() {
        bail!(
            "sops config {} does not exist; run anix secrets init first",
            sops_config.display()
        );
    }
    let (label, recipient) = resolve_recipient(ctx, host)?;
    let local_public = if ctx.age_key().is_file() {
        derive_age_public_key(ctx, &ctx.age_key()).ok()
    } else {
        None
    };
    let is_local_recipient = local_public.as_deref() == Some(recipient.as_str())
        || config::resolve_host_name()
            .map(|current| current == label)
            .unwrap_or(false);
    let existing = fs::read_to_string(&sops_config)
        .with_context(|| format!("reading {}", sops_config.display()))?;
    let existing_lines: Vec<String> = existing.lines().map(str::to_string).collect();
    validate_top_level_unique_keys(&existing_lines)?;
    let existing_fields = parse_age_fields(&existing_lines);
    validate_editable_creation_rules(&existing_lines, &existing_fields)?;
    if !extract_age_recipients(&existing)
        .iter()
        .any(|item| item == &recipient)
    {
        bail!(
            "age recipient {recipient} is not present in {}",
            sops_config.display()
        );
    }
    let secrets_file = ctx.secrets_file();
    let has_secrets = secrets_file.is_file();
    if has_secrets {
        require_program(
            ctx,
            "sops",
            "install sops to update encrypted secrets recipients",
        )?;
    }
    let mut actions = vec![format!(
        "remove recipient {recipient} from {}",
        sops_config.display()
    )];
    if is_local_recipient {
        actions.insert(
            0,
            "warning: this is the local host's own age recipient; ensure another recipient or the recovery key remains"
                .to_string(),
        );
    }
    let update_command = has_secrets.then(|| {
        format!(
            "sops --config {} updatekeys --yes {}",
            sops_config.display(),
            secrets_file.display()
        )
    });
    if let Some(command) = &update_command {
        actions.push(format!("run {command}"));
    }
    if dry_run {
        let _ = remove_age_recipient(&existing, &recipient)?;
        return Ok(RecipientReport {
            ok: true,
            command: "secrets remove-host",
            dry_run: true,
            changed: true,
            host: label,
            recipient,
            sops_config: sops_config.display().to_string(),
            secrets_file: secrets_file.display().to_string(),
            actions,
            message: "dry-run: would remove the age recipient".to_string(),
        });
    }
    if is_local_recipient {
        util::require_confirmation(
            "remove the LOCAL host age recipient from .sops.yaml (this host will lose access; keep the recovery key)",
            json,
            yes,
            dry_run,
        )?;
        util::require_confirmation(
            "confirm removing the LOCAL host age recipient a second time",
            json,
            yes,
            dry_run,
        )?;
    } else {
        util::require_confirmation(
            "remove the age recipient from .sops.yaml",
            json,
            yes,
            dry_run,
        )?;
    }
    let updated = remove_age_recipient(&existing, &recipient)?;
    with_updated_sops_config(&sops_config, &existing, &updated, || {
        if has_secrets {
            run_sops_updatekeys(ctx, &sops_config, &secrets_file)
        } else {
            Ok(())
        }
    })?;
    Ok(RecipientReport {
        ok: true,
        command: "secrets remove-host",
        dry_run: false,
        changed: true,
        host: label,
        recipient,
        sops_config: sops_config.display().to_string(),
        secrets_file: secrets_file.display().to_string(),
        actions,
        message: format!("removed age recipient from {}", sops_config.display()),
    })
}

fn emit_recipient(report: &RecipientReport, json: bool) {
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(report).unwrap_or_else(|_| {
                "{\"ok\":false,\"error\":\"serialization_failed\"}".to_string()
            })
        );
    } else {
        println!("{}", report.message);
        for action in &report.actions {
            println!("  - {action}");
        }
    }
}

#[derive(Debug, Serialize)]
struct RotateReport {
    ok: bool,
    command: &'static str,
    dry_run: bool,
    changed: bool,
    secrets_file: String,
    sops_config: String,
    actions: Vec<String>,
    message: String,
}

pub fn rotate(json: bool, yes: bool, dry_run: bool) -> Result<()> {
    let ctx = SecretsContext::current();
    let report = rotate_inner(&ctx, json, yes, dry_run)?;
    if json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        println!("{}", report.message);
        for action in &report.actions {
            println!("  - {action}");
        }
    }
    Ok(())
}

fn rotate_inner(
    ctx: &SecretsContext,
    json: bool,
    yes: bool,
    dry_run: bool,
) -> Result<RotateReport> {
    if !ctx.root.is_dir() {
        bail!(
            "config root {} does not exist; set ANIX_CONFIG_DIR or run anix install first",
            ctx.root.display()
        );
    }
    let sops_config = ctx.sops_config();
    let secrets_file = ctx.secrets_file();
    if !sops_config.is_file() || !secrets_file.is_file() {
        bail!(
            "secrets store is not initialized under {}; run anix secrets init first",
            ctx.root.display()
        );
    }
    let config_text = fs::read_to_string(&sops_config).unwrap_or_default();
    if extract_age_recipients(&config_text).is_empty() {
        bail!(
            "{} contains no age recipients; refusing to rotate secrets",
            sops_config.display()
        );
    }
    let secrets_text = fs::read_to_string(&secrets_file).unwrap_or_default();
    if !util::looks_sops_encrypted(&secrets_text) {
        bail!(
            "{} does not look sops-encrypted; refusing to rotate",
            secrets_file.display()
        );
    }
    let actions = vec![
        format!(
            "sops --config {} updatekeys --yes {}",
            sops_config.display(),
            secrets_file.display()
        ),
        format!(
            "sops --config {} rotate --in-place {}",
            sops_config.display(),
            secrets_file.display()
        ),
    ];
    if dry_run {
        return Ok(RotateReport {
            ok: true,
            command: "secrets rotate",
            dry_run: true,
            changed: true,
            secrets_file: secrets_file.display().to_string(),
            sops_config: sops_config.display().to_string(),
            actions,
            message: "dry-run: would rekey and rotate the secrets data key".to_string(),
        });
    }
    util::require_confirmation(
        "rotate the secrets data key (re-encrypts all secret values)",
        json,
        yes,
        dry_run,
    )?;
    require_program(ctx, "sops", "install sops to rotate secrets")?;
    let update = ctx
        .sops_command()
        .arg("--config")
        .arg(&sops_config)
        .arg("updatekeys")
        .arg("--yes")
        .arg(&secrets_file)
        .output()
        .context("running sops updatekeys")?;
    if !update.status.success() {
        bail!(
            "sops updatekeys failed: {}",
            util::summarize_output(&update.stderr, &update.stdout)
        );
    }
    let rotate = ctx
        .sops_command()
        .arg("--config")
        .arg(&sops_config)
        .arg("rotate")
        .arg("--in-place")
        .arg(&secrets_file)
        .output()
        .context("running sops rotate")?;
    if !rotate.status.success() {
        bail!(
            "sops rotate failed: {}",
            util::summarize_output(&rotate.stderr, &rotate.stdout)
        );
    }
    Ok(RotateReport {
        ok: true,
        command: "secrets rotate",
        dry_run: false,
        changed: true,
        secrets_file: secrets_file.display().to_string(),
        sops_config: sops_config.display().to_string(),
        actions,
        message: format!("rotated secrets in {}", secrets_file.display()),
    })
}

#[derive(Debug, Serialize)]
struct RecoveryReport {
    ok: bool,
    command: &'static str,
    dry_run: bool,
    created: bool,
    overwritten: bool,
    recovery_key: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    recovery_out: Option<String>,
    actions: Vec<String>,
    message: String,
}

struct RecoveryOutcome {
    report: RecoveryReport,
    print_key: Option<String>,
}

pub fn recovery(
    recovery_out: Option<&str>,
    force: bool,
    json: bool,
    yes: bool,
    dry_run: bool,
) -> Result<()> {
    let ctx = SecretsContext::current();
    let outcome = recovery_inner(&ctx, recovery_out, force, json, yes, dry_run)?;
    if json {
        println!("{}", serde_json::to_string_pretty(&outcome.report)?);
    } else {
        println!("{}", outcome.report.message);
        if let Some(path) = &outcome.report.recovery_out {
            println!("  recovery out: {path}");
        }
        for action in &outcome.report.actions {
            println!("  - {action}");
        }
        if let Some(key) = &outcome.print_key {
            println!("recovery key (printed once; store it securely):");
            println!("{key}");
        }
    }
    Ok(())
}

fn recovery_inner(
    ctx: &SecretsContext,
    recovery_out: Option<&str>,
    force: bool,
    json: bool,
    yes: bool,
    dry_run: bool,
) -> Result<RecoveryOutcome> {
    let recovery_key = ctx.recovery_key();
    let out_path = recovery_out
        .filter(|value| !value.trim().is_empty())
        .map(PathBuf::from);
    let key_exists = recovery_key.exists();
    let out_exists = out_path.as_ref().map(|path| path.exists()).unwrap_or(false);
    if (key_exists || out_exists) && !force {
        let location = if key_exists {
            recovery_key.display().to_string()
        } else {
            out_path.as_ref().unwrap().display().to_string()
        };
        bail!(
            "recovery key already exists at {location}; refusing to overwrite or re-print it (pass --force to rotate with confirmation)"
        );
    }
    if let Some(path) = &out_path {
        if let Some(parent) = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
        {
            if !parent.exists() {
                bail!("parent directory {} does not exist", parent.display());
            }
        }
    }
    let overwritten = key_exists || out_exists;
    if dry_run {
        let mut actions = vec![if key_exists {
            format!("replace existing recovery key {}", recovery_key.display())
        } else {
            format!(
                "generate recovery key and write host copy {}",
                recovery_key.display()
            )
        }];
        if let Some(path) = &out_path {
            if path != &recovery_key {
                actions.push(format!("write recovery key to {}", path.display()));
            }
        }
        return Ok(RecoveryOutcome {
            report: RecoveryReport {
                ok: true,
                command: "secrets recovery",
                dry_run: true,
                created: !key_exists,
                overwritten,
                recovery_key: recovery_key.display().to_string(),
                recovery_out: out_path.map(|path| path.display().to_string()),
                actions,
                message: "dry-run: would provision the recovery key (no key generated or printed)"
                    .to_string(),
            },
            print_key: None,
        });
    }
    if overwritten {
        util::require_confirmation("overwrite the existing recovery key", json, yes, dry_run)?;
    }
    let bytes = util::random_bytes(32)?;
    let key = util::hex_encode(&bytes);
    let content = format!("{key}\n");
    util::create_private_dir(&ctx.state_dir)?;
    util::create_private_dir(&ctx.state_dir.join("secrets"))?;
    if key_exists {
        util::write_private_replace(&recovery_key, content.as_bytes())?;
    } else {
        util::write_private_new(&recovery_key, content.as_bytes())?;
    }
    let mut actions = vec![format!(
        "{} recovery key host copy {}",
        if key_exists { "replaced" } else { "wrote" },
        recovery_key.display()
    )];
    if let Some(path) = &out_path {
        if path != &recovery_key {
            if out_exists {
                util::write_private_replace(path, content.as_bytes())?;
            } else {
                util::write_private_new(path, content.as_bytes())?;
            }
            actions.push(format!("wrote recovery key export {}", path.display()));
        }
    }
    let message = if json {
        if out_path.is_some() {
            "provisioned recovery key (secret value withheld from JSON output; written to recovery_out)"
        } else {
            "provisioned recovery key (secret value withheld from JSON output; use --recovery-out to save it or rerun without --json and --force to rotate)"
        }
    } else {
        "provisioned recovery key (secret value printed once to this console only)"
    };
    let report = RecoveryReport {
        ok: true,
        command: "secrets recovery",
        dry_run: false,
        created: !key_exists,
        overwritten,
        recovery_key: recovery_key.display().to_string(),
        recovery_out: out_path.map(|path| path.display().to_string()),
        actions,
        message: message.to_string(),
    };
    Ok(RecoveryOutcome {
        report,
        print_key: Some(key),
    })
}

pub fn doctor(json: bool) -> Result<DoctorReport> {
    let ctx = SecretsContext::current();
    let report = collect_doctor(&ctx);
    if json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        crate::doctor::print_human(&report);
    }
    Ok(report)
}

fn collect_doctor(ctx: &SecretsContext) -> DoctorReport {
    let mut checks = Vec::new();

    if ctx.root.is_dir() {
        checks.push(Check::new(
            "config-root",
            CheckStatus::Ok,
            format!("{} is present", ctx.root.display()),
        ));
    } else {
        checks.push(Check::new(
            "config-root",
            CheckStatus::Fail,
            format!("{} is missing", ctx.root.display()),
        ));
    }

    let sops_config = ctx.sops_config();
    let config_text = fs::read_to_string(&sops_config).ok();
    match &config_text {
        Some(text) => {
            let recipients = extract_age_recipients(text);
            if recipients.is_empty() {
                checks.push(Check::new(
                    "sops-config",
                    CheckStatus::Fail,
                    format!("{} has no age recipients", sops_config.display()),
                ));
            } else {
                checks.push(Check::new(
                    "sops-config",
                    CheckStatus::Ok,
                    format!(
                        "{} has {} age recipient(s)",
                        sops_config.display(),
                        recipients.len()
                    ),
                ));
            }
        }
        None => checks.push(Check::new(
            "sops-config",
            CheckStatus::Fail,
            format!("{} is missing or unreadable", sops_config.display()),
        )),
    }

    let age_key = ctx.age_key();
    let mut host_public = None;
    match fs::read_to_string(&age_key) {
        Ok(text) => {
            host_public = age_public_key_from_file(&age_key);
            if !text.contains("AGE-SECRET-KEY-") {
                checks.push(Check::new(
                    "host-age-key",
                    CheckStatus::Fail,
                    format!("{} does not look like an age secret key", age_key.display()),
                ));
            } else if util::is_private_file(&age_key) == Some(false) {
                checks.push(Check::new(
                    "host-age-key",
                    CheckStatus::Fail,
                    format!(
                        "{} has permissions {}; expected 0600",
                        age_key.display(),
                        util::mode_string(&age_key).unwrap_or_else(|| "unknown".to_string())
                    ),
                ));
            } else {
                checks.push(Check::new(
                    "host-age-key",
                    CheckStatus::Ok,
                    format!("{} is present with private permissions", age_key.display()),
                ));
            }
        }
        Err(_) => checks.push(Check::new(
            "host-age-key",
            CheckStatus::Fail,
            format!("{} is missing; run anix secrets init", age_key.display()),
        )),
    }

    if let (Some(public), Some(text)) = (&host_public, &config_text) {
        if extract_age_recipients(text)
            .iter()
            .any(|item| item == public)
        {
            checks.push(Check::new(
                "host-recipient",
                CheckStatus::Ok,
                format!("host recipient {} is listed in .sops.yaml", public),
            ));
        } else {
            checks.push(Check::new(
                "host-recipient",
                CheckStatus::Fail,
                "host age recipient is missing from .sops.yaml; run anix secrets init",
            ));
        }
    } else if host_public.is_none() && age_key.is_file() {
        checks.push(Check::new(
            "host-recipient",
            CheckStatus::Warn,
            "could not read host public key from age.key comment; use age-keygen -y to verify",
        ));
    }

    let secrets_file = ctx.secrets_file();
    match fs::read(&secrets_file) {
        Ok(bytes) => {
            let content = String::from_utf8_lossy(&bytes);
            if util::looks_sops_encrypted(&content) {
                checks.push(Check::new(
                    "secrets-file",
                    CheckStatus::Ok,
                    format!("{} is present and sops-encrypted", secrets_file.display()),
                ));
            } else {
                checks.push(Check::new(
                    "secrets-file",
                    CheckStatus::Fail,
                    format!("{} does not look sops-encrypted", secrets_file.display()),
                ));
            }
        }
        Err(_) => checks.push(Check::new(
            "secrets-file",
            CheckStatus::Fail,
            format!(
                "{} is missing; run anix secrets init",
                secrets_file.display()
            ),
        )),
    }

    let recovery_key = ctx.recovery_key();
    if recovery_key.is_file() {
        if util::is_private_file(&recovery_key) == Some(false) {
            checks.push(Check::new(
                "recovery-key",
                CheckStatus::Fail,
                format!(
                    "{} has permissions {}; expected 0600",
                    recovery_key.display(),
                    util::mode_string(&recovery_key).unwrap_or_else(|| "unknown".to_string())
                ),
            ));
        } else {
            checks.push(Check::new(
                "recovery-key",
                CheckStatus::Ok,
                format!(
                    "{} is present with private permissions",
                    recovery_key.display()
                ),
            ));
        }
    } else {
        checks.push(Check::new(
            "recovery-key",
            CheckStatus::Warn,
            format!(
                "{} is not provisioned; run anix secrets recovery",
                recovery_key.display()
            ),
        ));
    }

    for (name, program) in [("sops-binary", "sops"), ("age-keygen-binary", "age-keygen")] {
        if ctx.find_program(program).is_some() {
            checks.push(Check::new(
                name,
                CheckStatus::Ok,
                format!("{program} found in PATH"),
            ));
        } else {
            checks.push(Check::new(
                name,
                CheckStatus::Warn,
                format!("{program} not found in PATH"),
            ));
        }
    }

    DoctorReport::from_checks(checks)
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY_A: &str = "age1qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqq";
    const KEY_B: &str = "age1zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz";

    fn make_executable(path: &Path) {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
        }
        #[cfg(not(unix))]
        {
            let _ = path;
        }
    }

    #[test]
    fn age_recipient_validation_and_extraction() {
        assert!(is_age_recipient(KEY_A));
        assert!(is_age_recipient(KEY_B));
        assert!(!is_age_recipient("AGE-SECRET-KEY-1QQQ"));
        assert!(!is_age_recipient("age1"));
        assert!(!is_age_recipient("host"));
        let text = format!(
            "creation_rules:\n  - path_regex: secrets/.*\\.yaml$\n    age: {KEY_A},{KEY_B}\n"
        );
        let found = extract_age_recipients(&text);
        assert_eq!(found, vec![KEY_A.to_string(), KEY_B.to_string()]);
    }

    #[test]
    fn ensure_recipient_preserves_existing_config() {
        let original = format!(
            "# keep me\ncreation_rules:\n  - path_regex: secrets/.*\\.yaml$\n    age: {KEY_A}\n"
        );
        let updated = ensure_age_recipient(&original, KEY_B);
        assert!(updated.contains("# keep me"));
        assert!(updated.contains(&format!("age: {KEY_A},{KEY_B}")));
        assert_eq!(
            extract_age_recipients(&updated),
            vec![KEY_A.to_string(), KEY_B.to_string()]
        );
        assert_eq!(ensure_age_recipient(&updated, KEY_B), updated);

        let created = ensure_age_recipient("", KEY_A);
        assert!(created.contains("creation_rules:"));
        assert!(created.contains(&format!("age: {KEY_A}")));
    }

    #[test]
    fn ensure_and_remove_block_recipient() {
        let original = format!(
            "creation_rules:\n  - path_regex: secrets/.*\\.yaml$\n    age: >-\n      {KEY_A}\n"
        );
        let updated = ensure_age_recipient(&original, KEY_B);
        assert!(updated.contains(&format!("age: [{KEY_A}, {KEY_B}]")));
        assert!(!updated.contains(">-"));
        assert!(!updated.contains(&format!("      {KEY_A}")));
        assert_eq!(
            extract_age_recipients(&updated),
            vec![KEY_A.to_string(), KEY_B.to_string()]
        );
        validate_sops_yaml_structure(&updated).unwrap();
        let removed = remove_age_recipient(&updated, KEY_A).unwrap();
        assert!(removed.contains(&format!("age: [{KEY_B}]")));
        assert_eq!(extract_age_recipients(&removed), vec![KEY_B.to_string()]);
        validate_sops_yaml_structure(&removed).unwrap();

        let original_two = format!(
            "creation_rules:\n  - age: |\n      {KEY_A}\n      {KEY_B}\n"
        );
        let removed_two = remove_age_recipient(&original_two, KEY_A).unwrap();
        assert!(removed_two.contains(&format!("age: [{KEY_B}]")));
        assert_eq!(
            extract_age_recipients(&removed_two),
            vec![KEY_B.to_string()]
        );
        validate_sops_yaml_structure(&removed_two).unwrap();
    }

    #[test]
    fn remove_recipient_rejects_missing_and_last() {
        let only_a = format!("creation_rules:\n  - age: {KEY_A}\n");
        let err = remove_age_recipient(&only_a, KEY_A).unwrap_err();
        assert!(format!("{err:#}").contains("last age recipient"));
        let both = format!("creation_rules:\n  - age: {KEY_A},{KEY_B}\n");
        let err =
            remove_age_recipient(&both, "age1missingmissingmissingmissingmissing").unwrap_err();
        assert!(format!("{err:#}").contains("not present"));
        let removed = remove_age_recipient(&both, KEY_A).unwrap();
        assert_eq!(extract_age_recipients(&removed), vec![KEY_B.to_string()]);
    }

    #[test]
    fn encrypted_marker_detection() {
        assert!(util::looks_sops_encrypted("sops:\n  mac: ENC[AAA]\n"));
        assert!(util::looks_sops_encrypted("value: ENC[BBB]"));
        assert!(!util::looks_sops_encrypted("value: plaintext"));
    }

    #[test]
    fn yaml_parser_handles_comments_anchors_flow_lists_and_example() {
        let flow = format!(
            "# header {KEY_B}\nkeys:\n  # ignored: &ignored {KEY_B}\n  personal: &personal {KEY_A}\ncreation_rules:\n  - path_regex: secrets/.*\\.yaml$\n    age: [*personal]\n"
        );
        assert_eq!(extract_age_recipients(&flow), vec![KEY_A.to_string()]);
        let added_flow = ensure_age_recipient(&flow, KEY_B);
        assert!(added_flow.contains(&format!("age: [*personal, {KEY_B}]")));
        assert!(added_flow.contains(&format!("# header {KEY_B}")));
        assert_eq!(
            extract_age_recipients(&added_flow),
            vec![KEY_A.to_string(), KEY_B.to_string()]
        );
        let removed_flow = remove_age_recipient(&added_flow, KEY_A).unwrap();
        assert_eq!(extract_age_recipients(&removed_flow), vec![KEY_B.to_string()]);
        assert!(removed_flow.contains(&format!("age: [{KEY_B}]")));

        let commented = format!(
            "# creation_rules:\n#   - age: {KEY_B}\ncreation_rules:\n  - age: {KEY_A} # {KEY_B}\n"
        );
        assert_eq!(extract_age_recipients(&commented), vec![KEY_A.to_string()]);

        let example = include_str!("../../config/.sops.yaml.example");
        assert!(extract_age_recipients(example).is_empty());
        let concrete = example.replace(
            "personal: &personal age1...",
            &format!("personal: &personal {KEY_A}"),
        );
        assert_eq!(extract_age_recipients(&concrete), vec![KEY_A.to_string()]);
        let updated = ensure_age_recipient(&concrete, KEY_B);
        assert!(updated.contains("# amac: &amac age1..."));
        assert!(updated.contains(&format!("      - {KEY_B}")));
        assert_eq!(
            extract_age_recipients(&updated),
            vec![KEY_A.to_string(), KEY_B.to_string()]
        );
        assert_eq!(remove_age_recipient(&updated, KEY_B).unwrap(), concrete);
        let without_personal = remove_age_recipient(&updated, KEY_A).unwrap();
        assert_eq!(
            extract_age_recipients(&without_personal),
            vec![KEY_B.to_string()]
        );
    }

    #[test]
    fn sops_config_is_restored_on_failure() {
        let base =
            std::env::temp_dir().join(format!("anix-sops-restore-test-{}", util::unique_suffix()));
        fs::create_dir_all(&base).unwrap();
        let config_path = base.join(".sops.yaml");
        let original = format!("creation_rules:\n  - age: {KEY_A}\n");
        let updated = format!("creation_rules:\n  - age: {KEY_A},{KEY_B}\n");
        fs::write(&config_path, &original).unwrap();
        let err = with_updated_sops_config(&config_path, &original, &updated, || -> Result<()> {
            bail!("updatekeys failed")
        })
        .unwrap_err();
        assert!(format!("{err:#}").contains("updatekeys failed"));
        assert_eq!(fs::read_to_string(&config_path).unwrap(), original);

        fs::remove_file(&config_path).unwrap();
        let err = with_updated_sops_config(&config_path, "", &updated, || -> Result<()> {
            bail!("encrypt failed")
        })
        .unwrap_err();
        assert!(format!("{err:#}").contains("encrypt failed"));
        assert!(!config_path.exists());
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn sops_command_sets_age_key_file_when_unset() {
        let base = std::env::temp_dir().join(format!(
            "anix-sops-env-test-{}",
            util::unique_suffix()
        ));
        let ctx = SecretsContext {
            root: base.join("root"),
            state_dir: base.join("state"),
            bin_dir: None,
        };
        fs::create_dir_all(ctx.state_dir.join("secrets")).unwrap();
        fs::write(ctx.age_key(), "# public key: placeholder\n").unwrap();
        if std::env::var_os("SOPS_AGE_KEY_FILE").is_none() {
            let command = ctx.sops_command();
            let found = command
                .get_envs()
                .find(|(key, _)| *key == "SOPS_AGE_KEY_FILE")
                .and_then(|(_, value)| value)
                .map(|value| value.to_os_string());
            assert_eq!(found, Some(ctx.age_key().into_os_string()));
        }
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn resolve_recipient_does_not_fall_back_to_local_key_for_unknown_host() {
        let base = std::env::temp_dir().join(format!(
            "anix-resolve-test-{}",
            util::unique_suffix()
        ));
        let ctx = SecretsContext {
            root: base.join("root"),
            state_dir: base.join("state"),
            bin_dir: None,
        };
        fs::create_dir_all(ctx.state_dir.join("secrets")).unwrap();
        fs::write(ctx.age_key(), format!("# public key: {KEY_A}\n")).unwrap();
        let unknown = "not-the-local-host-xyz";
        let err = resolve_recipient(&ctx, unknown).unwrap_err();
        let message = format!("{err:#}");
        assert!(message.contains("no age key found"));
        assert!(message.contains(
            &ctx.state_dir
                .join("secrets")
                .join(format!("{unknown}.age.key"))
                .display()
                .to_string()
        ));
        assert!(message.contains(
            &ctx.state_dir
                .join("secrets")
                .join(format!("{unknown}.key"))
                .display()
                .to_string()
        ));
        assert!(!message.contains(&ctx.age_key().display().to_string()));

        if let Ok(local_host) = config::resolve_host_name() {
            if local_host != unknown {
                let (label, public) = resolve_recipient(&ctx, &local_host).unwrap();
                assert_eq!(label, local_host);
                assert_eq!(public, KEY_A);
            }
        }
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn removing_local_recipient_requires_extra_confirmation() {
        let base = std::env::temp_dir().join(format!(
            "anix-remove-local-test-{}",
            util::unique_suffix()
        ));
        let root = base.join("root");
        let state = base.join("state");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(state.join("secrets")).unwrap();
        let config_path = root.join(".sops.yaml");
        let config = format!("creation_rules:\n  - age: {KEY_A}\n");
        fs::write(&config_path, &config).unwrap();
        let ctx = SecretsContext {
            root,
            state_dir: state,
            bin_dir: None,
        };
        fs::write(ctx.age_key(), format!("# public key: {KEY_A}\n")).unwrap();
        let err = remove_host_inner(&ctx, KEY_A, true, false, false).unwrap_err();
        let message = format!("{err:#}");
        assert!(message.contains("LOCAL host age recipient"), "{message}");
        assert_eq!(fs::read_to_string(&config_path).unwrap(), config);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn inline_alias_is_updated_without_corrupting_yaml() {
        let text = format!(
            "keys:\n  personal: &personal {KEY_A}\ncreation_rules:\n  - age: *personal # keep\n"
        );
        assert_eq!(extract_age_recipients(&text), vec![KEY_A.to_string()]);
        let updated = ensure_age_recipient(&text, KEY_B);
        assert!(updated.contains(&format!("age: [*personal, {KEY_B}] # keep")));
        assert_eq!(
            extract_age_recipients(&updated),
            vec![KEY_A.to_string(), KEY_B.to_string()]
        );
        let removed = remove_age_recipient(&updated, KEY_A).unwrap();
        assert_eq!(extract_age_recipients(&removed), vec![KEY_B.to_string()]);
    }

    #[test]
    fn add_host_restores_sops_config_after_updatekeys_failure() {
        let base = std::env::temp_dir().join(format!(
            "anix-add-host-retry-test-{}",
            util::unique_suffix()
        ));
        let root = base.join("root");
        let state = base.join("state");
        let bin = base.join("bin");
        fs::create_dir_all(root.join("secrets")).unwrap();
        fs::create_dir_all(&state).unwrap();
        fs::create_dir_all(&bin).unwrap();
        let config_path = root.join(".sops.yaml");
        let original = format!("creation_rules:\n  - age: {KEY_A}\n");
        fs::write(&config_path, &original).unwrap();
        fs::write(
            root.join("secrets/secrets.yaml"),
            "sops:\n  mac: ENC[AAA]\n",
        )
        .unwrap();
        let sops = bin.join("sops");
        fs::write(
            &sops,
            "#!/bin/sh\necho updatekeys-boom >&2\nexit 1\n",
        )
        .unwrap();
        make_executable(&sops);
        let ctx = SecretsContext {
            root: root.clone(),
            state_dir: state,
            bin_dir: Some(bin.clone()),
        };
        let err = add_host_inner(&ctx, KEY_B, false, true, false).unwrap_err();
        assert!(format!("{err:#}").contains("sops updatekeys failed"));
        assert_eq!(fs::read_to_string(&config_path).unwrap(), original);

        fs::write(&sops, "#!/bin/sh\nexit 0\n").unwrap();
        make_executable(&sops);
        let report = add_host_inner(&ctx, KEY_B, false, true, false).unwrap();
        assert!(report.changed);
        assert_eq!(
            extract_age_recipients(&fs::read_to_string(&config_path).unwrap()),
            vec![KEY_A.to_string(), KEY_B.to_string()]
        );
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn inline_and_empty_creation_rules_layouts_are_safe() {
        let inline = format!(
            "creation_rules: [{{path_regex: secrets/.*\\.yaml$, age: {KEY_A}}}]\n"
        );
        let err = ensure_age_recipient_checked(&inline, KEY_B).unwrap_err();
        assert!(format!("{err:#}").contains("inline creation_rules"));
        assert_eq!(ensure_age_recipient(&inline, KEY_B), inline);
        assert_eq!(inline.matches("creation_rules:").count(), 1);

        let empty_flow = format!("creation_rules: [] # keep\n");
        let updated = ensure_age_recipient_checked(&empty_flow, KEY_B).unwrap();
        assert_eq!(updated.matches("creation_rules:").count(), 1);
        assert!(updated.contains("creation_rules: # keep"));
        assert_eq!(extract_age_recipients(&updated), vec![KEY_B.to_string()]);
        validate_sops_yaml_structure(&updated).unwrap();
        let with_a = ensure_age_recipient_checked(&updated, KEY_A).unwrap();
        assert_eq!(with_a.matches("creation_rules:").count(), 1);
        assert_eq!(
            extract_age_recipients(&with_a),
            vec![KEY_B.to_string(), KEY_A.to_string()]
        );
        validate_sops_yaml_structure(&with_a).unwrap();
    }

    #[test]
    fn remove_host_refuses_shared_anchor_without_false_success() {
        let text = format!(
            "keys:\n  a: &a {KEY_A}\n  b: &b {KEY_B}\n  both: &both [*a, *b]\ncreation_rules:\n  - age: *both\n"
        );
        assert_eq!(
            extract_age_recipients(&text),
            vec![KEY_A.to_string(), KEY_B.to_string()]
        );
        let err = remove_age_recipient(&text, KEY_A).unwrap_err();
        let message = format!("{err:#}");
        assert!(
            message.contains("still referenced") && message.contains("shared anchor"),
            "{message}"
        );
        assert_eq!(
            extract_age_recipients(&text),
            vec![KEY_A.to_string(), KEY_B.to_string()]
        );

        let base = std::env::temp_dir().join(format!(
            "anix-shared-anchor-test-{}",
            util::unique_suffix()
        ));
        let root = base.join("root");
        fs::create_dir_all(&root).unwrap();
        let config_path = root.join(".sops.yaml");
        fs::write(&config_path, &text).unwrap();
        let ctx = SecretsContext {
            root,
            state_dir: base.join("state"),
            bin_dir: None,
        };
        let err = remove_host_inner(&ctx, KEY_A, false, true, false).unwrap_err();
        let message = format!("{err:#}");
        assert!(message.contains("still referenced"), "{message}");
        assert_eq!(fs::read_to_string(&config_path).unwrap(), text);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn ensure_recipient_adds_to_every_creation_rule() {
        let partial = format!(
            "creation_rules:\n  - path_regex: ^secrets/\n    age: {KEY_A},{KEY_B}\n  - path_regex: ^local/\n    age:\n      - {KEY_A}\n"
        );
        let updated = ensure_age_recipient_checked(&partial, KEY_B).unwrap();
        assert_ne!(updated, partial);
        let lines: Vec<String> = updated.lines().map(str::to_string).collect();
        let fields = parse_age_fields(&lines);
        assert_eq!(fields.len(), 2);
        assert!(fields
            .iter()
            .all(|field| field.recipients.iter().any(|item| item == KEY_B)));
        assert_eq!(
            extract_age_recipients(&updated),
            vec![KEY_A.to_string(), KEY_B.to_string()]
        );
        validate_sops_yaml_structure(&updated).unwrap();
        assert_eq!(
            ensure_age_recipient_checked(&updated, KEY_B).unwrap(),
            updated
        );
    }

    #[test]
    fn init_existing_secrets_runs_updatekeys_and_rolls_back_on_failure() {
        let base = std::env::temp_dir().join(format!(
            "anix-init-existing-test-{}",
            util::unique_suffix()
        ));
        let root = base.join("root");
        let state = base.join("state");
        let bin = base.join("bin");
        fs::create_dir_all(root.join("secrets")).unwrap();
        fs::create_dir_all(state.join("secrets")).unwrap();
        fs::create_dir_all(&bin).unwrap();
        let config_path = root.join(".sops.yaml");
        let original_config = format!("creation_rules:\n  - age: {KEY_B}\n");
        fs::write(&config_path, &original_config).unwrap();
        let secrets_path = root.join("secrets/secrets.yaml");
        let encrypted = "sops:\n  mac: ENC[AAA]\n";
        fs::write(&secrets_path, encrypted).unwrap();
        let age_key = state.join("secrets/age.key");
        fs::write(&age_key, format!("# public key: {KEY_A}\nAGE-SECRET-KEY-1FAKE\n")).unwrap();
        util::set_private_permissions(&age_key).unwrap();
        let sops_log = base.join("sops.log");
        let sops = bin.join("sops");
        fs::write(
            &sops,
            format!(
                "#!/bin/sh\necho \"$*\" >> \"{}\"\nexit 0\n",
                sops_log.display()
            ),
        )
        .unwrap();
        make_executable(&sops);
        let ctx = SecretsContext {
            root: root.clone(),
            state_dir: state,
            bin_dir: Some(bin),
        };
        let report = init_inner(&ctx, true, true, false).unwrap();
        assert!(report.changed);
        let configured = fs::read_to_string(&config_path).unwrap();
        assert_eq!(
            extract_age_recipients(&configured),
            vec![KEY_B.to_string(), KEY_A.to_string()]
        );
        validate_sops_yaml_structure(&configured).unwrap();
        let logged = fs::read_to_string(&sops_log).unwrap_or_default();
        assert!(logged.contains("updatekeys"), "{logged}");
        assert_eq!(fs::read_to_string(&secrets_path).unwrap(), encrypted);

        fs::write(&config_path, &original_config).unwrap();
        fs::write(&sops, "#!/bin/sh\necho updatekeys-boom >&2\nexit 1\n").unwrap();
        make_executable(&sops);
        let err = init_inner(&ctx, true, true, false).unwrap_err();
        assert!(format!("{err:#}").contains("sops updatekeys failed"));
        assert_eq!(fs::read_to_string(&config_path).unwrap(), original_config);
        assert_eq!(fs::read_to_string(&secrets_path).unwrap(), encrypted);
        let _ = fs::remove_dir_all(&base);
    }

    fn generate_test_age_public_key(dir: &Path, name: &str) -> Option<String> {
        let path = dir.join(name);
        let output = std::process::Command::new("age-keygen")
            .arg("-o")
            .arg(&path)
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        let text = fs::read_to_string(&path).ok()?;
        text.lines()
            .find_map(|line| {
                line.split_once("public key:")
                    .map(|(_, key)| key.trim().to_string())
            })
            .filter(|key| key.starts_with("age1"))
    }

    #[test]
    fn add_host_updates_all_creation_rules_when_partially_present() {
        let base = std::env::temp_dir().join(format!(
            "anix-partial-add-host-test-{}",
            util::unique_suffix()
        ));
        let root = base.join("root");
        fs::create_dir_all(&root).unwrap();
        let config_path = root.join(".sops.yaml");
        let original = format!(
            "creation_rules:\n  - path_regex: ^secrets/\n    age: {KEY_A},{KEY_B}\n  - path_regex: ^local/\n    age:\n      - {KEY_A}\n"
        );
        fs::write(&config_path, &original).unwrap();
        let ctx = SecretsContext {
            root: root.clone(),
            state_dir: base.join("state"),
            bin_dir: None,
        };
        let report = add_host_inner(&ctx, KEY_B, false, true, false).unwrap();
        assert!(report.changed, "{}", report.message);
        let updated = fs::read_to_string(&config_path).unwrap();
        assert_ne!(updated, original);
        let lines: Vec<String> = updated.lines().map(str::to_string).collect();
        let fields = parse_age_fields(&lines);
        assert_eq!(fields.len(), 2);
        assert!(fields
            .iter()
            .all(|field| field.recipients.iter().any(|item| item == KEY_B)));
        assert_eq!(
            extract_age_recipients(&updated),
            vec![KEY_A.to_string(), KEY_B.to_string()]
        );
        validate_sops_yaml_structure(&updated).unwrap();

        let again = add_host_inner(&ctx, KEY_B, false, true, false).unwrap();
        assert!(!again.changed);
        assert_eq!(fs::read_to_string(&config_path).unwrap(), updated);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn flow_map_creation_rule_is_refused_unchanged_for_add_and_remove() {
        let base = std::env::temp_dir().join(format!(
            "anix-flow-map-rule-test-{}",
            util::unique_suffix()
        ));
        let root = base.join("root");
        fs::create_dir_all(&root).unwrap();
        let config_path = root.join(".sops.yaml");
        let original = format!(
            "creation_rules:\n  - path_regex: ^secrets/\n    age: {KEY_A}\n  - {{path_regex: ^other/, age: {KEY_A}}}\n"
        );
        fs::write(&config_path, &original).unwrap();
        let ctx = SecretsContext {
            root: root.clone(),
            state_dir: base.join("state"),
            bin_dir: None,
        };
        let err = add_host_inner(&ctx, KEY_B, false, true, false).unwrap_err();
        let message = format!("{err:#}");
        assert!(
            message.contains("flow-style") || message.contains("unsupported"),
            "{message}"
        );
        assert_eq!(fs::read_to_string(&config_path).unwrap(), original);

        let err = remove_host_inner(&ctx, KEY_B, false, true, false).unwrap_err();
        let message = format!("{err:#}");
        assert!(
            message.contains("flow-style") || message.contains("unsupported"),
            "{message}"
        );
        assert!(!message.contains("not present"), "{message}");
        assert_eq!(fs::read_to_string(&config_path).unwrap(), original);

        let err = remove_age_recipient(&original, KEY_B).unwrap_err();
        let message = format!("{err:#}");
        assert!(
            message.contains("flow-style") || message.contains("unsupported"),
            "{message}"
        );
        assert!(!message.contains("not present"), "{message}");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn block_scalar_anchor_survives_add_and_remove() {
        let original = format!(
            "creation_rules:\n  - path_regex: .*\n    age: &x >-\n      {KEY_A}\n  - path_regex: nevermatch\n    age: *x\n"
        );
        let updated = ensure_age_recipient_checked(&original, KEY_B).unwrap();
        assert!(
            updated.contains(&format!("age: &x [{KEY_A}, {KEY_B}]")),
            "{updated}"
        );
        assert!(updated.contains("age: *x"), "{updated}");
        validate_sops_yaml_structure(&updated).unwrap();
        assert_eq!(
            extract_age_recipients(&updated),
            vec![KEY_A.to_string(), KEY_B.to_string()]
        );

        let removed_b = remove_age_recipient(&updated, KEY_B).unwrap();
        assert!(
            removed_b.contains(&format!("age: &x [{KEY_A}]")),
            "{removed_b}"
        );
        assert!(removed_b.contains("age: *x"), "{removed_b}");
        validate_sops_yaml_structure(&removed_b).unwrap();

        let removed_a = remove_age_recipient(&updated, KEY_A).unwrap();
        assert!(
            removed_a.contains(&format!("age: &x [{KEY_B}]")),
            "{removed_a}"
        );
        assert!(removed_a.contains("age: *x"), "{removed_a}");
        validate_sops_yaml_structure(&removed_a).unwrap();
    }

    #[test]
    fn block_scalar_anchor_passes_real_sops_when_available() {
        let base = std::env::temp_dir().join(format!(
            "anix-anchor-real-sops-test-{}",
            util::unique_suffix()
        ));
        let keys_dir = base.join("keys");
        fs::create_dir_all(&keys_dir).unwrap();
        let Some(key_a) = generate_test_age_public_key(&keys_dir, "a.key") else {
            let _ = fs::remove_dir_all(&base);
            return;
        };
        let Some(key_b) = generate_test_age_public_key(&keys_dir, "b.key") else {
            let _ = fs::remove_dir_all(&base);
            return;
        };
        let sops_available = matches!(
            std::process::Command::new("sops").arg("--version").output(),
            Ok(output) if output.status.success()
        );
        if !sops_available {
            let _ = fs::remove_dir_all(&base);
            return;
        }

        let root = base.join("root");
        fs::create_dir_all(root.join("secrets")).unwrap();
        let config_path = root.join(".sops.yaml");
        let original = format!(
            "creation_rules:\n  - path_regex: .*\n    age: &x >-\n      {key_a}\n  - path_regex: nevermatch\n    age: *x\n"
        );
        let updated = ensure_age_recipient_checked(&original, &key_b).unwrap();
        assert!(
            updated.contains(&format!("age: &x [{key_a}, {key_b}]")),
            "{updated}"
        );
        assert!(updated.contains("age: *x"), "{updated}");
        fs::write(&config_path, &updated).unwrap();
        let plain = root.join("secrets/plain.yaml");
        let encrypted = root.join("secrets/enc.yaml");
        fs::write(&plain, "hello: world\n").unwrap();
        let encrypted_ok = matches!(
            std::process::Command::new("sops")
                .arg("--config")
                .arg(&config_path)
                .arg("--output")
                .arg(&encrypted)
                .arg("--encrypt")
                .arg(&plain)
                .status(),
            Ok(status) if status.success()
        );
        let encrypted_text = fs::read_to_string(&encrypted).unwrap_or_default();
        assert!(encrypted_ok, "sops encrypt failed for anchored config");
        assert!(encrypted_text.contains("ENC["), "{encrypted_text}");

        let removed = remove_age_recipient(&updated, &key_b).unwrap();
        assert!(
            removed.contains(&format!("age: &x [{key_a}]")),
            "{removed}"
        );
        assert!(removed.contains("age: *x"), "{removed}");
        fs::write(&config_path, &removed).unwrap();
        let plain2 = root.join("secrets/plain2.yaml");
        let encrypted2 = root.join("secrets/enc2.yaml");
        fs::write(&plain2, "bye: world\n").unwrap();
        let encrypted2_ok = matches!(
            std::process::Command::new("sops")
                .arg("--config")
                .arg(&config_path)
                .arg("--output")
                .arg(&encrypted2)
                .arg("--encrypt")
                .arg(&plain2)
                .status(),
            Ok(status) if status.success()
        );
        assert!(encrypted2_ok, "sops encrypt failed after anchor-preserving removal");
        assert!(
            fs::read_to_string(&encrypted2)
                .unwrap_or_default()
                .contains("ENC["),
            "second encryption missing ENC marker"
        );
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn init_dry_run_without_key_mentions_recipient_add_and_updatekeys() {
        let base = std::env::temp_dir().join(format!(
            "anix-init-dry-run-no-key-test-{}",
            util::unique_suffix()
        ));
        let root = base.join("root");
        fs::create_dir_all(root.join("secrets")).unwrap();
        fs::write(
            root.join(".sops.yaml"),
            format!("creation_rules:\n  - age: {KEY_A}\n"),
        )
        .unwrap();
        fs::write(
            root.join("secrets/secrets.yaml"),
            "sops:\n  mac: ENC[AAA]\n",
        )
        .unwrap();
        let ctx = SecretsContext {
            root,
            state_dir: base.join("state"),
            bin_dir: None,
        };
        let report = init_inner(&ctx, false, true, true).unwrap();
        assert!(report.changed);
        assert!(
            report
                .actions
                .iter()
                .any(|action| action.contains("add new host age recipient")),
            "{:?}",
            report.actions
        );
        assert!(
            report
                .actions
                .iter()
                .any(|action| action.contains("updatekeys")),
            "{:?}",
            report.actions
        );
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn ensure_recipient_rejects_duplicate_top_level_keys_before_unchanged() {
        let text = format!(
            "keys:\n  one: {KEY_A}\nkeys:\n  two: {KEY_B}\ncreation_rules:\n  - age: {KEY_A}\n"
        );
        let err = ensure_age_recipient_checked(&text, KEY_A).unwrap_err();
        let message = format!("{err:#}");
        assert!(message.contains("duplicate top-level key"), "{message}");
    }

    #[test]
    fn fake_binaries_secrets_flow() {
        let base =
            std::env::temp_dir().join(format!("anix-secrets-test-{}", util::unique_suffix()));
        let root = base.join("root");
        let state = base.join("state");
        let bin = base.join("bin");
        fs::create_dir_all(root.join("hosts")).unwrap();
        fs::create_dir_all(&bin).unwrap();
        let sops_log = base.join("sops.log");
        let sops_env_log = base.join("sops-env.log");

        let age_keygen = bin.join("age-keygen");
        let age_script = format!(
            r#"#!/bin/sh
if [ "$1" = "-o" ]; then
  printf '# public key: {key}\nAGE-SECRET-KEY-1FAKEFAKEFAKE\n' > "$2"
  exit 0
fi
if [ "$1" = "-y" ]; then
  echo {key}
  exit 0
fi
exit 1
"#,
            key = KEY_A
        );
        fs::write(&age_keygen, age_script).unwrap();
        make_executable(&age_keygen);

        let sops = bin.join("sops");
        let sops_script = format!(
            r#"#!/bin/sh
echo "$SOPS_AGE_KEY_FILE" >> "{envlog}"
case "$*" in
  *--encrypt*)
    printf 'sops:\n  age: ENC[FAKE]\n'
    exit 0
    ;;
  *updatekeys*)
    echo updatekeys >> "{log}"
    exit 0
    ;;
  *rotate*)
    echo rotate >> "{log}"
    exit 0
    ;;
  *edit*)
    exit 0
    ;;
esac
exit 1
"#,
            log = sops_log.display(),
            envlog = sops_env_log.display()
        );
        fs::write(&sops, sops_script).unwrap();
        make_executable(&sops);

        let ctx = SecretsContext {
            root: root.clone(),
            state_dir: state.clone(),
            bin_dir: Some(bin.clone()),
        };
        let init = init_inner(&ctx, true, true, false).unwrap();
        assert!(init.changed);
        assert_eq!(init.age_public_key.as_deref(), Some(KEY_A));
        assert!(ctx.age_key().is_file());
        assert!(root.join(".sops.yaml").is_file());
        assert!(root.join("secrets/secrets.yaml").is_file());
        assert!(util::is_private_file(&ctx.age_key()).unwrap());
        if std::env::var_os("SOPS_AGE_KEY_FILE").is_none() {
            let env_logged = fs::read_to_string(&sops_env_log).unwrap_or_default();
            assert!(env_logged.contains(&ctx.age_key().display().to_string()));
        }

        let again = init_inner(&ctx, true, true, false).unwrap();
        assert!(!again.changed);

        let added = add_host_inner(&ctx, KEY_B, false, true, false).unwrap();
        assert!(added.changed);
        let recipients =
            extract_age_recipients(&fs::read_to_string(root.join(".sops.yaml")).unwrap());
        assert_eq!(recipients.len(), 2);
        assert!(sops_log.is_file());
        let _ = fs::remove_file(&sops_log);

        let removed = remove_host_inner(&ctx, KEY_B, false, true, false).unwrap();
        assert!(removed.changed);
        let recipients =
            extract_age_recipients(&fs::read_to_string(root.join(".sops.yaml")).unwrap());
        assert_eq!(recipients.len(), 1);

        let rotated = rotate_inner(&ctx, false, true, false).unwrap();
        assert!(rotated.changed);
        let log = fs::read_to_string(&sops_log).unwrap_or_default();
        assert!(log.contains("updatekeys"));
        assert!(log.contains("rotate"));

        let out = base.join("recovery.out");
        let recovery =
            recovery_inner(&ctx, Some(out.to_str().unwrap()), false, false, true, false).unwrap();
        assert!(recovery.report.created);
        let key = recovery.print_key.clone().unwrap();
        assert_eq!(fs::read_to_string(ctx.recovery_key()).unwrap().trim(), key);
        assert_eq!(fs::read_to_string(&out).unwrap().trim(), key);
        assert!(util::is_private_file(&ctx.recovery_key()).unwrap());
        let json = serde_json::to_string(&recovery.report).unwrap();
        assert!(!json.contains(&key));

        let on_existing = recovery_inner(&ctx, None, false, false, false, false);
        assert!(on_existing.is_err());

        let doctor = collect_doctor(&ctx);
        assert!(doctor.healthy, "doctor: {doctor:?}");

        let _ = fs::remove_dir_all(&base);
    }
}
