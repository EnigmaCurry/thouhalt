//! Reading a shell line: which commands it runs, and whether all of it was
//! understood. Parsed with tree-sitter, never pattern matched.

use tree_sitter::{Node, Parser};

/// Stands for a word whose value cannot be known from the text (`$x`, `$(..)`).
pub const UNKNOWN: &str = "\u{fffd}";

#[derive(Debug, Default)]
pub struct Line {
    /// Every command found anywhere in the line, as its words.
    pub commands: Vec<Vec<String>>,
    /// The files the line redirects into or out of (`> out.txt`).
    pub redirects: Vec<Redirect>,
    /// True when the line is only plain commands with literal words, joined
    /// by `|`, `&&`, `||` or `;`, with redirects to and from named files.
    /// Anything else (a substitution, a variable, a here-document, a loop, a
    /// subshell) makes it false.
    pub understood: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Redirect {
    pub path: String,
    /// False for `< file`.
    pub write: bool,
}

pub fn parse(text: &str) -> Line {
    let mut parser = Parser::new();
    if parser.set_language(&tree_sitter_bash::LANGUAGE.into()).is_err() {
        return Line::default();
    }
    let Some(tree) = parser.parse(text, None) else {
        return Line::default();
    };
    let mut line = Line { commands: vec![], redirects: vec![], understood: true };
    walk(tree.root_node(), text.as_bytes(), &mut line);
    if line.commands.is_empty() {
        line.understood = false;
    }
    line
}

fn walk(node: Node, src: &[u8], line: &mut Line) {
    if node.is_error() || node.is_missing() {
        line.understood = false;
    }
    match node.kind() {
        "command" => command(node, src, line),
        "program" | "pipeline" | "list" | "redirected_statement" => each(node, src, line),
        "comment" => {}
        kind if !node.is_named() => {
            if !matches!(kind, "|" | "&&" | "||" | ";" | "\n") {
                line.understood = false;
            }
        }
        "file_redirect" => redirect(node, src, line),
        _ => {
            line.understood = false;
            each(node, src, line);
        }
    }
}

fn redirect(node: Node, src: &[u8], line: &mut Line) {
    let mut cursor = node.walk();
    let operator = node.children(&mut cursor).find(|c| !c.is_named()).map(|c| c.kind()).unwrap_or("");
    // `2>&1` and `>&-` move a descriptor and name no file.
    if matches!(operator, ">&" | "<&" | ">&-" | "<&-") {
        return;
    }
    match node.child_by_field_name("destination").and_then(|n| literal(n, src)) {
        Some(path) => line.redirects.push(Redirect { path, write: operator != "<" }),
        None => {
            line.understood = false;
            each(node, src, line);
        }
    }
}

fn each(node: Node, src: &[u8], line: &mut Line) {
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        walk(child, src, line);
    }
}

fn command(node: Node, src: &[u8], line: &mut Line) {
    let mut words = Vec::new();
    let mut inner = Vec::new();
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if child.kind() == "file_redirect" {
            redirect(child, src, line);
            continue;
        }
        let part = if child.kind() == "command_name" { child.named_child(0).unwrap_or(child) } else { child };
        match literal(part, src) {
            Some(word) => words.push(word),
            None => {
                line.understood = false;
                // `FOO=1 cmd` and `cmd <<< x` are not words of the command.
                if !matches!(child.kind(), "variable_assignment" | "herestring_redirect") {
                    words.push(UNKNOWN.to_string());
                }
                inner.push(child);
            }
        }
    }
    if !words.is_empty() {
        line.commands.push(words);
    }
    // Commands inside a substitution are still commands the line runs.
    for child in inner {
        each(child, src, line);
    }
}

/// The value of a word, when the text alone says what it is.
fn literal(node: Node, src: &[u8]) -> Option<String> {
    let text = || node.utf8_text(src).ok().map(str::to_string);
    match node.kind() {
        "word" => text().map(|t| unescape(&t)),
        "number" => text(),
        "raw_string" => text().map(|t| t.trim_matches('\'').to_string()),
        "string" => {
            let mut out = String::new();
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                match child.kind() {
                    "\"" => {}
                    "string_content" => out.push_str(child.utf8_text(src).ok()?),
                    _ => return None,
                }
            }
            Some(out)
        }
        "concatenation" => {
            let mut out = String::new();
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                out.push_str(&literal(child, src)?);
            }
            Some(out)
        }
        _ => None,
    }
}

fn unescape(word: &str) -> String {
    let mut out = String::with_capacity(word.len());
    let mut chars = word.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            if let Some(next) = chars.next() {
                out.push(next);
            }
        } else {
            out.push(c);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(line: &Line) -> Vec<String> {
        line.commands.iter().map(|c| c.join(" ")).collect()
    }

    #[test]
    fn plain_commands_are_understood() {
        let line = parse("cargo test parser && git status | head -n 5");
        assert!(line.understood);
        assert_eq!(words(&line), ["cargo test parser", "git status", "head -n 5"]);
    }

    #[test]
    fn quotes_are_taken_off() {
        let line = parse(r#"grep -r "two words" 'src/a b' c\ d"#);
        assert!(line.understood);
        assert_eq!(line.commands[0], ["grep", "-r", "two words", "src/a b", "c d"]);
    }

    #[test]
    fn a_redirect_names_its_file() {
        let line = parse("echo hi > /etc/passwd");
        assert!(line.understood);
        assert_eq!(words(&line), ["echo hi"]);
        assert_eq!(line.redirects, [Redirect { path: "/etc/passwd".into(), write: true }]);

        let line = parse("sort < in.txt 2>&1 | head -3 2>/dev/null");
        assert!(line.understood);
        assert_eq!(words(&line), ["sort", "head -3"]);
        assert_eq!(
            line.redirects,
            [Redirect { path: "in.txt".into(), write: false }, Redirect { path: "/dev/null".into(), write: true }]
        );

        assert!(!parse("echo hi > $OUT").understood);
        assert!(!parse("cat <<EOF\nhi\nEOF").understood);
    }

    #[test]
    fn a_substitution_is_not_understood_and_its_command_is_found() {
        let line = parse("echo $(sudo cat /etc/shadow)");
        assert!(!line.understood);
        assert!(words(&line).contains(&"sudo cat /etc/shadow".to_string()));
    }

    #[test]
    fn a_variable_is_not_understood() {
        assert!(!parse("rm -rf $HOME").understood);
        assert!(!parse("FOO=1 cargo build").understood);
        assert!(!parse("for f in *; do rm $f; done").understood);
        assert!(!parse("(cd /tmp; ls)").understood);
    }

    #[test]
    fn nothing_is_not_understood() {
        assert!(!parse("").understood);
        assert!(!parse("# only a comment").understood);
    }
}
