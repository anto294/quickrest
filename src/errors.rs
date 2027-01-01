//! The code of each error, as QR-3003, and what there is to say of it beside its words.
//!
//! An error has a name, as `storage_no_answer`: the API, the history and the texts go by it. People are told a code as well. It
//! is the same in every version and in every language, so they can look it up, search for it and tell it to somebody. Which name
//! has which number is in web/errors.js, which the page reads too, with the page of the documentation that has more; what an
//! error means and what to do about it are texts ("explain.*"). docs/reference/errors.md has them all: a test here holds it
//! against them, and writes it (CONTRIBUTING.md).

use std::sync::LazyLock;

use serde_json::Value;

use crate::alerts;

/// The script of the page that has the numbers.
const SCRIPT: &str = include_str!("../web/errors.js");
/// Where the numbers begin in it, and where they end: between the two it is JSON.
const LIST: [&str; 2] = ["\nconst ERRORS = ", "\n};"];
/// How a code begins.
const HEAD: &str = "QR-";
/// Where the documentation is read.
const DOCUMENTATION: &str = "https://docs.drsprojects.app/quickrest/";

// ---------------------------
//   Known
// ---------------------------
/// An error that has a number.
#[derive(Debug)]
pub struct Known {
    /// Its name.
    pub name: String,
    /// Its number, which goes to no other.
    pub number: u64,
    /// The page of the documentation that has more, and its section ("storages#certificates"), when there is one.
    see: String,
}

// ---------------------------
//   Known impl
// ---------------------------
impl Known {
    /// Its code, as people read it.
    pub fn code(&self) -> String {
        format!("{HEAD}{}", self.number)
    }

    /// Its words, without the address, the name or the number that each has where it is said.
    pub fn words(&self) -> String {
        static HOLES: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(r"\{[a-z_]+\}").expect("a valid pattern"));
        let words = alerts::texts("en").get(&format!("error.{}", self.name)).cloned();
        HOLES.replace_all(&words.unwrap_or_default(), "…").into_owned()
    }

    /// What it means and what to do about it; "" when its words say that.
    pub fn explained(&self) -> String {
        alerts::texts("en")
            .get(&format!("explain.{}", self.name))
            .cloned()
            .unwrap_or_default()
    }

    /// The address of the documentation that has more; "" when there is none.
    pub fn address(&self) -> String {
        if self.see.is_empty() {
            return String::new();
        }
        let (page, section) = self.see.split_once('#').unwrap_or((&self.see, ""));
        let section = if section.is_empty() {
            String::new()
        } else {
            format!("#{section}")
        };
        format!("{DOCUMENTATION}{page}/{section}")
    }
}

/// Every error that has a number, in their order.
static ALL: LazyLock<Vec<Known>> = LazyLock::new(|| {
    let list = SCRIPT.split_once(LIST[0]).and_then(|(_, rest)| rest.split_once(LIST[1]));
    let list = list.map_or_else(String::new, |(list, _)| format!("{list}}}"));
    let list: serde_json::Map<String, Value> = serde_json::from_str(&list).unwrap_or_default();
    let known = |(name, entry): (String, Value)| {
        let see = entry["see"].as_str().unwrap_or_default().to_string();
        entry["number"].as_u64().map(|number| Known { name, number, see })
    };
    let mut all: Vec<Known> = list.into_iter().filter_map(known).collect();
    all.sort_by_key(|one| one.number);
    all
});

// ---------------------------
//   find
// ---------------------------
/// The error that somebody asks for: by its code (QR-3003, or 3003), or by its name.
pub fn find(asked: &str) -> Option<&'static Known> {
    let asked = asked.trim().to_ascii_lowercase();
    let number = asked
        .trim_start_matches("qr")
        .trim_start_matches(['-', ' '])
        .parse::<u64>()
        .ok();
    ALL.iter().find(|one| Some(one.number) == number || one.name == asked)
}

// ---------------------------
//   code
// ---------------------------
/// The code of an error by its name, for a log or a program; "" for a name that has none.
pub fn code(name: &str) -> String {
    ALL.iter().find(|one| one.name == name).map_or_else(String::new, Known::code)
}

// ---------------------------
//   mark
// ---------------------------
/// The same as it goes after a word of a log: " (QR-3003)", or nothing.
pub fn mark(name: &str) -> String {
    let code = code(name);
    if code.is_empty() { code } else { format!(" ({code})") }
}

// ---------------------------
//   with_code
// ---------------------------
/// The words of an error with its code after them, when there is more to say of it than they do: what withCode() of the page
/// does.
pub fn with_code(words: &str, name: &str) -> String {
    let known = ALL.iter().find(|one| one.name == name);
    let known = known.filter(|one| !one.see.is_empty() || !one.explained().is_empty());
    known.map_or_else(|| words.to_string(), |one| format!("{words} ({})", one.code()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{BTreeMap, BTreeSet};
    use std::fmt::Write as _;

    /// The page of the documentation that has them all, and where its list begins and ends.
    const PAGE: &str = "docs/reference/errors.md";
    const MARKS: [&str; 2] = [
        "<!-- the list, written by a test of src/errors.rs -->\n",
        "<!-- the end of the list -->\n",
    ];
    /// The parts, by the first digit of their numbers.
    const PARTS: [(u64, &str); 7] = [
        (1, "QuickRest itself"),
        (2, "People and signing in"),
        (3, "Storages, and the way to them"),
        (4, "Repositories, keys and maintenance"),
        (5, "Plans and backups"),
        (6, "Restores and downloads"),
        (9, "What is written in a field"),
    ];

    /// A file of the repository.
    fn read(path: &str) -> String {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(path);
        std::fs::read_to_string(&path).unwrap_or_else(|err| panic!("{}: {err}", path.display()))
    }

    /// Each error that there are words for has a number, of one of the parts and of no other error, and no number is of an
    /// error without words.
    #[test]
    fn each_error_has_its_number() {
        let texts = alerts::texts("en");
        let names = |head: &str| -> BTreeSet<String> {
            let names = texts.keys().filter_map(|key| key.strip_prefix(head));
            names.map(str::to_string).collect()
        };
        let known: BTreeSet<String> = ALL.iter().map(|one| one.name.clone()).collect();
        assert_eq!(known, names("error."));
        let without: Vec<_> = names("explain.").difference(&known).cloned().collect();
        assert!(without.is_empty(), "explained, and no error: {without:?}");
        let numbers: BTreeSet<u64> = ALL.iter().map(|one| one.number).collect();
        assert_eq!(numbers.len(), ALL.len(), "a number is of two errors");
        for one in ALL.iter() {
            assert!(PARTS.iter().any(|(part, _)| *part == one.number / 1000), "{one:?}");
        }
        // One line each, in their order: a new one goes at the end of its part.
        let lines = SCRIPT.lines().filter_map(|line| line.strip_prefix("  \""));
        let order: Vec<&str> = lines.filter_map(|line| line.split('"').next()).collect();
        assert_eq!(order, ALL.iter().map(|one| one.name.as_str()).collect::<Vec<_>>());
        // What is released stays as it is: these are of the parts' first ones, and of some that people meet.
        for (name, number) in [
            ("unknown", 1001),
            ("unauthorized", 2001),
            ("storage_no_answer", 3003),
            ("repo_locked", 4002),
            ("backup_incomplete", 5006),
            ("restore_full", 6004),
            ("required", 9001),
        ] {
            assert_eq!(code(name), format!("QR-{number}"));
        }
    }

    /// An error is found by its code, however it is written, and by its name; its code is said where there is more to know of
    /// it than its words.
    #[test]
    fn what_is_asked_for_is_found() {
        for asked in ["QR-3003", "qr-3003", "3003", " QR 3003 ", "storage_no_answer"] {
            assert_eq!(find(asked).unwrap().name, "storage_no_answer", "{asked}");
        }
        assert!(["QR-3999", "0", "", "storage"].iter().all(|asked| find(asked).is_none()));
        let one = find("storage_no_answer").unwrap();
        assert!(
            one.words().starts_with("The server does not answer at …: "),
            "{}",
            one.words()
        );
        assert!(one.explained().starts_with("Nothing came back in 20 seconds."));
        assert_eq!(
            one.address(),
            "https://docs.drsprojects.app/quickrest/storages/#test-it-the-green-dot"
        );
        assert_eq!(with_code("It is off.", "storage_no_answer"), "It is off. (QR-3003)");
        for name in ["required", "already_queued", "of another version"] {
            assert_eq!(with_code("It is off.", name), "It is off.");
        }
        assert_eq!(
            (code("required"), code("of another version")),
            ("QR-9001".into(), String::new())
        );
        assert_eq!(
            (mark("required"), mark("of another version")),
            (" (QR-9001)".into(), String::new())
        );
    }

    /// The name of a heading in an address, as GitHub and the site make it.
    fn anchor(heading: &str) -> String {
        let plain = heading.trim_start_matches('#').trim().replace(['`', '*'], "").to_lowercase();
        let kept = plain.chars().filter(|c| c.is_alphanumeric() || [' ', '-', '_'].contains(c));
        kept.collect::<String>().replace(' ', "-")
    }

    /// The list of them in the page: those that there is more to say of one by one, with a name of their own in its address, and
    /// the others in a table.
    fn list() -> String {
        let site: Value = serde_json::from_str(&read("docs/site.json")).unwrap();
        let pages: BTreeMap<String, (String, String)> = site["sections"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|section| section["pages"].as_array().unwrap())
            .map(|page| {
                let text = |key: &str| page[key].as_str().unwrap().to_string();
                (text("page"), (text("file"), text("title")))
            })
            .collect();
        let cell = |text: &str| {
            text.replace('|', "\\|")
                .replace('\n', " ")
                .replace('<', "&lt;")
                .replace('*', "\\*")
        };
        let mut list = String::new();
        for (part, title) in PARTS {
            let _ = writeln!(list, "\n## {title}");
            let mut plain = String::new();
            for one in ALL.iter().filter(|one| one.number / 1000 == part) {
                if one.see.is_empty() && one.explained().is_empty() {
                    let _ = writeln!(plain, "| {} | {} | `{}` |", one.code(), cell(&one.words()), one.name);
                    continue;
                }
                let _ = writeln!(list, "\n#### {}\n\n**{}**", one.code(), cell(&one.words()));
                if !one.explained().is_empty() {
                    let _ = writeln!(list, "\n{}", cell(&one.explained()));
                }
                let more = (!one.see.is_empty()).then(|| {
                    let (page, section) = one.see.split_once('#').unwrap_or((&one.see, ""));
                    let (file, title) = pages.get(page).unwrap_or_else(|| panic!("{}: no page {page}", one.name));
                    let text = read(file);
                    let heading = text
                        .lines()
                        .filter(|line| line.starts_with('#'))
                        .find(|line| anchor(line) == section);
                    assert!(
                        section.is_empty() || heading.is_some(),
                        "{}: {file} has no section {section}",
                        one.name
                    );
                    let name = heading.map_or_else(String::new, |line| format!(", {}", line.trim_start_matches('#').trim()));
                    let place = file.strip_prefix("docs/").map_or_else(
                        || format!("../../{file}"),
                        |file| {
                            file.strip_prefix("reference/")
                                .map_or_else(|| format!("../{file}"), str::to_string)
                        },
                    );
                    let section = if section.is_empty() {
                        String::new()
                    } else {
                        format!("#{section}")
                    };
                    format!("[{title}{name}]({place}{section}) · ")
                });
                let _ = writeln!(list, "\n{}`{}`", more.unwrap_or_default(), one.name);
            }
            if !plain.is_empty() {
                let _ = writeln!(
                    list,
                    "\nThe words of these say all there is to say:\n\n| Code | Words | Name |\n|---|---|---|"
                );
                list.push_str(&plain);
            }
        }
        list.push('\n');
        list
    }

    /// The page of the documentation has each of them as it is, and leads to sections that are there. With QUICKREST_WRITE_DOCS
    /// its list is written anew.
    #[test]
    fn the_documentation_has_them_all() {
        let page = read(PAGE);
        let (head, rest) = page.split_once(MARKS[0]).expect("where the list begins");
        let (there, tail) = rest.split_once(MARKS[1]).expect("where the list ends");
        let wanted = list();
        if std::env::var_os("QUICKREST_WRITE_DOCS").is_some() {
            let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(PAGE);
            std::fs::write(path, format!("{head}{}{wanted}{}{tail}", MARKS[0], MARKS[1])).unwrap();
            return;
        }
        let odd = there.lines().zip(wanted.lines()).find(|(there, wanted)| there != wanted);
        assert!(
            there == wanted,
            "{PAGE} is not as the errors are: QUICKREST_WRITE_DOCS=1 cargo test --lib errors:: writes it. The first line that differs: {odd:?}"
        );
    }
}
