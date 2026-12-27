//! The Fox guides, embedded in the `fox` binary for `fox mcp`'s
//! `fox_docs_search` and `fox_docs_read` tools.
//!
//! [`GUIDES`] names every file of `docs/en` and `docs/es`; the
//! `the_embedded_guides_are_every_guide` test fails when a guide is added,
//! renamed or removed without updating the list, so the binary never serves
//! a stale set. Search is deterministic: sections are ranked by how many
//! query terms they contain, then by a score that weighs heading matches
//! over text matches, then by their order in the guides.
//!
//! Each guide also carries its status from the reviewed catalog
//! `website/llms.json` (the source of `llms.txt`): the catalog's status for a
//! listed guide, `unlisted` for a guide the catalog excludes. The status says
//! what kind of document a guide is, not that everything in it is built. A
//! guide may describe what this version does not have, so its hits and reads
//! carry a notice (see [`Guide::notice`]): [`NOT_IMPLEMENTED`] for a guide the
//! catalog marks `"full": false`, [`DESIGN_DOCUMENT`] for any other `design` or
//! `planned` guide. The `the_guide_statuses_match_the_llms_catalog` test fails
//! when this table and the catalog differ.

/// One guide, in English and Spanish.
pub(crate) struct Guide {
    /// The file name without `.md`, such as `getting-started`.
    pub(crate) name: &'static str,
    /// The status in `website/llms.json`: `available`, `experimental`,
    /// `design`, `planned` or `reference`; `unlisted` for an excluded guide.
    pub(crate) status: &'static str,
    /// True for a design this fox version does not implement: `"full":
    /// false` in the catalog, which lists it in `llms.txt` as a link only.
    pub(crate) link_only: bool,
    pub(crate) en: &'static str,
    pub(crate) es: &'static str,
}

/// The notice on every search hit and read of a guide the catalog marks
/// `"full": false`.
pub(crate) const NOT_IMPLEMENTED: &str = "Design, not implemented in this fox version";

/// The notice on every search hit and read of any other `design` or
/// `planned` guide: an accepted design may be only partly built.
pub(crate) const DESIGN_DOCUMENT: &str = "Design document: parts may not be built yet; check with fox check or fox inspect before relying on it";

impl Guide {
    /// The notice for a guide that may describe what this version does not
    /// have: [`NOT_IMPLEMENTED`] for a link-only guide, [`DESIGN_DOCUMENT`]
    /// for any other `design` or `planned` guide, `None` for the rest.
    pub(crate) fn notice(&self) -> Option<&'static str> {
        if self.link_only {
            Some(NOT_IMPLEMENTED)
        } else if matches!(self.status, "design" | "planned") {
            Some(DESIGN_DOCUMENT)
        } else {
            None
        }
    }

    /// The line that starts the text of every read of a guide with a
    /// notice, followed by a blank line.
    pub(crate) fn notice_line(&self) -> Option<String> {
        self.notice().map(|notice| {
            format!(
                "> {notice}. (Guide {:?}, status {}.)\n\n",
                self.name, self.status
            )
        })
    }

    pub(crate) fn text(&self, lang: Lang) -> &'static str {
        match lang {
            Lang::En => self.en,
            Lang::Es => self.es,
        }
    }
}

/// The language of a guide.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Lang {
    #[default]
    En,
    Es,
}

impl Lang {
    pub(crate) fn code(self) -> &'static str {
        match self {
            Self::En => "en",
            Self::Es => "es",
        }
    }
}

macro_rules! guides {
    (@link_only) => { false };
    (@link_only link_only) => { true };
    ($($name:literal => $status:literal $([$flag:ident])?),* $(,)?) => {
        /// Every guide of `docs/en` and `docs/es`, sorted by name.
        pub(crate) const GUIDES: &[Guide] = &[$(Guide {
            name: $name,
            status: $status,
            link_only: guides!(@link_only $($flag)?),
            en: include_str!(concat!("../../../docs/en/", $name, ".md")),
            es: include_str!(concat!("../../../docs/es/", $name, ".md")),
        }),*];
    };
}

guides!(
    "adapters" => "design",
    "agents" => "available",
    "ai" => "available",
    "architecture" => "reference",
    "auth" => "available",
    "composition" => "experimental",
    "deploy" => "available",
    "diagnostics" => "experimental",
    "documents" => "available",
    "engine" => "experimental",
    "events" => "available",
    "examples" => "available",
    "expressions" => "design",
    "fox-language" => "design",
    "fuzzing" => "reference",
    "generators" => "experimental",
    "getting-started" => "available",
    "health" => "available",
    "helpers" => "design",
    "home" => "unlisted",
    "http-adapters" => "available",
    "index" => "unlisted",
    "inspect" => "experimental",
    "islands" => "design" [link_only],
    "lambda" => "available",
    "llms" => "available",
    "mcp" => "experimental",
    "migration" => "reference",
    "mobile-acceptance" => "unlisted",
    "mobile-h5-h7" => "unlisted",
    "models" => "available",
    "plugin-api" => "experimental",
    "plugins" => "design",
    "press-kit" => "unlisted",
    "realtime" => "available",
    "redis" => "available",
    "release-notes" => "reference",
    "release-readiness" => "unlisted",
    "resilience" => "available",
    "resources" => "design",
    "roadmap" => "reference",
    "rooms" => "available",
    "security" => "design",
    "sites" => "available",
    "sites-web" => "unlisted",
    "sql" => "available",
    "stack-review" => "unlisted",
    "telemetry" => "available",
    "types" => "design",
    "vectors" => "available",
    "vision" => "reference",
    "wasm" => "experimental",
    "web-controls" => "available",
);

/// The guide called `name` (`.md` may be included).
pub(crate) fn guide(name: &str) -> Option<&'static Guide> {
    let name = name.strip_suffix(".md").unwrap_or(name);
    GUIDES.iter().find(|guide| guide.name == name)
}

/// The names of every guide, for errors that list them.
pub(crate) fn names() -> Vec<&'static str> {
    GUIDES.iter().map(|guide| guide.name).collect()
}

/// A part of a guide that starts at a Markdown heading (or at the start, for
/// text before the first heading) and runs to the next heading of any level.
#[derive(Debug)]
pub(crate) struct Section {
    /// The heading text, without `#`; empty for text before the first heading.
    pub(crate) heading: &'static str,
    /// `#` count (1 to 6); 0 for text before the first heading.
    pub(crate) level: usize,
    /// The heading's anchor: lowercase letters, digits and `-`.
    pub(crate) anchor: String,
    /// Byte range of the section in the guide, heading line included.
    pub(crate) start: usize,
    pub(crate) end: usize,
}

/// The heading level and text of a Markdown ATX heading line.
fn heading(line: &str) -> Option<(usize, &str)> {
    let level = line.bytes().take_while(|&byte| byte == b'#').count();
    let rest = &line[level..];
    ((1..=6).contains(&level) && (rest.is_empty() || rest.starts_with(' ')))
        .then(|| (level, rest.trim().trim_end_matches('#').trim_end()))
}

/// An anchor for a heading: lowercase alphanumerics, spaces and `-` become
/// `-`, everything else is dropped.
pub(crate) fn anchor(heading: &str) -> String {
    let mut anchor = String::new();
    for c in heading.chars().flat_map(char::to_lowercase) {
        if c.is_alphanumeric() {
            anchor.push(c);
        } else if (c == ' ' || c == '-') && !anchor.ends_with('-') {
            anchor.push('-');
        }
    }
    anchor.trim_matches('-').to_owned()
}

/// The sections of `text`, in order. Lines inside fenced code blocks are
/// never headings.
pub(crate) fn sections(text: &'static str) -> Vec<Section> {
    let mut sections = vec![Section {
        heading: "",
        level: 0,
        anchor: String::new(),
        start: 0,
        end: text.len(),
    }];
    let mut fence: Option<&str> = None;
    let mut offset = 0;
    for line in text.split_inclusive('\n') {
        let trimmed = line.trim_end_matches(['\n', '\r']);
        let start = trimmed.trim_start();
        if let Some(marker) = fence {
            if start.starts_with(marker) && start.trim_start_matches(marker).trim().is_empty() {
                fence = None;
            }
        } else if start.starts_with("```") || start.starts_with("~~~") {
            fence = Some(&start[..3]);
        } else if let Some((level, title)) = heading(trimmed) {
            if let Some(last) = sections.last_mut() {
                last.end = offset;
            }
            sections.push(Section {
                heading: title,
                level,
                anchor: anchor(title),
                start: offset,
                end: text.len(),
            });
        }
        offset += line.len();
    }
    // Drop an empty preamble.
    if sections.len() > 1 && text[..sections[0].end].trim().is_empty() {
        sections.remove(0);
    }
    sections
}

/// The section of `text` whose heading or anchor is `wanted` (compared
/// without case), with its subsections: up to the next heading of the same
/// or a higher level. Returns the heading and the byte range.
pub(crate) fn find_section(
    text: &'static str,
    wanted: &str,
) -> Option<(&'static str, usize, usize)> {
    let all = sections(text);
    let wanted = wanted.trim().trim_start_matches('#').trim();
    let lowered = wanted.to_lowercase();
    let index = all.iter().position(|section| {
        section.level > 0
            && (section.heading.to_lowercase() == lowered || section.anchor == anchor(wanted))
    })?;
    let found = &all[index];
    let end = all[index + 1..]
        .iter()
        .find(|section| section.level <= found.level)
        .map_or(text.len(), |section| section.start);
    Some((found.heading, found.start, end))
}

/// The words of `text`, lowercased: runs of letters, digits and `_`.
fn words(text: &str) -> Vec<String> {
    text.split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .filter(|word| !word.is_empty())
        .map(str::to_lowercase)
        .collect()
}

/// The search terms of a query: its distinct words, in order.
pub(crate) fn terms(query: &str) -> Vec<String> {
    let mut terms: Vec<String> = Vec::new();
    for word in words(query) {
        if !terms.contains(&word) {
            terms.push(word);
        }
    }
    terms
}

/// One search result.
#[derive(Debug, serde::Serialize)]
pub(crate) struct Hit {
    pub(crate) guide: &'static str,
    /// The guide's status (see [`Guide::status`]).
    pub(crate) status: &'static str,
    /// The guide's notice (see [`Guide::notice`]).
    pub(crate) notice: Option<&'static str>,
    /// The heading of the matching section; empty for a guide's preamble.
    pub(crate) section: &'static str,
    pub(crate) anchor: String,
    pub(crate) snippet: String,
    pub(crate) score: u32,
    /// How many of the query's terms the section contains.
    pub(crate) matched_terms: usize,
}

/// The longest snippet, in characters.
const SNIPPET: usize = 240;

/// Search every guide in `lang` for `terms` (from [`terms`]). A section
/// matches when it contains at least one term as a whole word or a word
/// prefix. Results are sorted by matched terms, then score, then guide and
/// section order, and cut to `limit`.
pub(crate) fn search(terms: &[String], lang: Lang, limit: usize) -> Vec<Hit> {
    let mut hits = Vec::new();
    for (guide_index, guide) in GUIDES.iter().enumerate() {
        let text = guide.text(lang);
        for (section_index, section) in sections(text).into_iter().enumerate() {
            let heading_words = words(section.heading);
            let body = &text[section.start..section.end];
            let body_words = words(body);
            let name_words = words(guide.name);
            let mut score = 0;
            let mut matched = 0;
            for term in terms {
                let matches = |word: &String| word == term || word.starts_with(term.as_str());
                let exact = |word: &String| word == term;
                let in_heading = heading_words.iter().filter(|w| matches(w)).count() as u32;
                let in_body = body_words.iter().filter(|w| matches(w)).count() as u32;
                let exact_body = body_words.iter().filter(|w| exact(w)).count() as u32;
                let in_name = name_words.iter().any(matches);
                if in_heading + in_body == 0 && !in_name {
                    continue;
                }
                matched += 1;
                score += 10 * in_heading.min(3) + in_body.min(10) + exact_body.min(10);
                if in_name {
                    score += 4;
                }
            }
            if matched == 0 {
                continue;
            }
            // The whole query as a phrase.
            if terms.len() > 1 {
                let phrase = terms.join(" ");
                if words(section.heading).join(" ").contains(&phrase) {
                    score += 20;
                }
                if body_words.join(" ").contains(&phrase) {
                    score += 8;
                }
            }
            hits.push((
                guide_index,
                section_index,
                Hit {
                    guide: guide.name,
                    status: guide.status,
                    notice: guide.notice(),
                    section: section.heading,
                    anchor: section.anchor.clone(),
                    snippet: snippet(body, section.heading, terms),
                    score,
                    matched_terms: matched,
                },
            ));
        }
    }
    hits.sort_by(|(ga, sa, a), (gb, sb, b)| {
        b.matched_terms
            .cmp(&a.matched_terms)
            .then(b.score.cmp(&a.score))
            .then(ga.cmp(gb))
            .then(sa.cmp(sb))
    });
    hits.into_iter()
        .take(limit)
        .map(|(_, _, hit)| hit)
        .collect()
}

/// A short excerpt of a section's text around the first term it contains,
/// with whitespace collapsed and the heading line left out.
fn snippet(body: &str, heading: &str, terms: &[String]) -> String {
    let text = if heading.is_empty() {
        body
    } else {
        body.split_once('\n').map_or("", |(_, rest)| rest)
    };
    // The language links under a guide's title are not content.
    let text: String = text
        .lines()
        .filter(|line| !(line.starts_with("[Guide](") || line.starts_with("[Guía](")))
        .flat_map(str::split_whitespace)
        .collect::<Vec<_>>()
        .join(" ");
    let lowered: Vec<char> = text.chars().flat_map(char::to_lowercase).collect();
    let chars: Vec<char> = text.chars().collect();
    // Lowercasing can change the length of some characters; fall back to
    // the start when it does.
    let at = if lowered.len() == chars.len() {
        let lowered: String = lowered.iter().collect();
        terms
            .iter()
            .filter_map(|term| lowered.find(term.as_str()))
            .min()
            .map_or(0, |byte| lowered[..byte].chars().count())
    } else {
        0
    };
    let start = at.saturating_sub(SNIPPET / 3);
    let end = (start + SNIPPET).min(chars.len());
    let mut out = String::new();
    if start > 0 {
        out.push('…');
    }
    out.extend(&chars[start..end]);
    if end < chars.len() {
        out.push('…');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The guide names of `docs/<lang>`, sorted.
    fn files(lang: &str) -> Vec<String> {
        let directory = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("docs")
            .join(lang);
        let mut names: Vec<String> = std::fs::read_dir(&directory)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .filter_map(|name| name.strip_suffix(".md").map(str::to_owned))
            .collect();
        names.sort();
        names
    }

    #[test]
    fn the_embedded_guides_are_every_guide() {
        let embedded: Vec<String> = GUIDES.iter().map(|guide| guide.name.to_owned()).collect();
        let mut sorted = embedded.clone();
        sorted.sort();
        assert_eq!(embedded, sorted, "keep GUIDES sorted by name");
        for lang in ["en", "es"] {
            assert_eq!(
                files(lang),
                embedded,
                "docs/{lang} and GUIDES in src/bin/fox/docs.rs differ: add or remove the guide in the guides! list"
            );
        }
    }

    /// Every guide's status and link-only flag in `website/llms.json`,
    /// the source of `llms.txt`.
    fn catalog() -> std::collections::BTreeMap<String, (String, bool)> {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("website/llms.json");
        let catalog: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let mut statuses = std::collections::BTreeMap::new();
        for section in catalog["sections"].as_array().unwrap() {
            for entry in section["guides"].as_array().unwrap() {
                let name = entry["guide"]
                    .as_str()
                    .unwrap()
                    .strip_suffix(".md")
                    .unwrap();
                let status = entry["status"].as_str().unwrap().to_owned();
                let link_only = entry
                    .get("full")
                    .is_some_and(|full| !full.as_bool().unwrap());
                statuses.insert(name.to_owned(), (status, link_only));
            }
        }
        for name in catalog["excluded"].as_object().unwrap().keys() {
            let name = name.strip_suffix(".md").unwrap();
            statuses.insert(name.to_owned(), ("unlisted".to_owned(), false));
        }
        statuses
    }

    #[test]
    fn the_guide_statuses_match_the_llms_catalog() {
        let embedded: std::collections::BTreeMap<String, (String, bool)> = GUIDES
            .iter()
            .map(|guide| {
                (
                    guide.name.to_owned(),
                    (guide.status.to_owned(), guide.link_only),
                )
            })
            .collect();
        assert_eq!(
            embedded,
            catalog(),
            "the statuses in the guides! list of src/bin/fox/docs.rs and website/llms.json differ: \
             copy the catalog's status (unlisted for an excluded guide) and mark \
             [link_only] exactly the guides with \"full\": false"
        );
        let islands = guide("islands").unwrap();
        assert_eq!(
            (islands.status, islands.notice()),
            ("design", Some(NOT_IMPLEMENTED))
        );
        assert_eq!(guide("plugins").unwrap().notice(), Some(DESIGN_DOCUMENT));
        assert_eq!(guide("inspect").unwrap().notice(), None);
        // Every status of the catalog has a defined notice.
        for guide in GUIDES {
            match guide.status {
                "design" | "planned" => assert!(guide.notice().is_some(), "{}", guide.name),
                "available" | "experimental" | "reference" | "unlisted" => {
                    assert_eq!(guide.notice(), None, "{}", guide.name)
                }
                other => panic!("{}: unknown status {other}", guide.name),
            }
        }
    }

    #[test]
    fn search_hits_carry_the_notice_of_their_guide() {
        let hits = search(&terms("hydration"), Lang::En, 20);
        let islands: Vec<_> = hits.iter().filter(|hit| hit.guide == "islands").collect();
        assert!(!islands.is_empty(), "{hits:#?}");
        for hit in &hits {
            let guide = guide(hit.guide).unwrap();
            assert_eq!(hit.status, guide.status);
            assert_eq!(hit.notice, guide.notice());
        }
        assert!(
            islands
                .iter()
                .all(|hit| hit.notice == Some(NOT_IMPLEMENTED))
        );
        let plugins = search(&terms("plugin phases"), Lang::En, 20);
        assert!(
            plugins
                .iter()
                .any(|hit| hit.guide == "plugins" && hit.notice == Some(DESIGN_DOCUMENT)),
            "{plugins:#?}"
        );
    }

    #[test]
    fn sections_skip_code_fences_and_find_subsections() {
        let text: &'static str = "Intro\n# Title\nA\n## Install it\n```sh\n# not a heading\n```\nB\n### Detail\nC\n## Next\nD\n";
        let all = sections(text);
        let headings: Vec<_> = all.iter().map(|s| (s.level, s.heading)).collect();
        assert_eq!(
            headings,
            [
                (0, ""),
                (1, "Title"),
                (2, "Install it"),
                (3, "Detail"),
                (2, "Next")
            ]
        );
        let (heading, start, end) = find_section(text, "install-it").unwrap();
        assert_eq!(heading, "Install it");
        assert_eq!(
            &text[start..end],
            "## Install it\n```sh\n# not a heading\n```\nB\n### Detail\nC\n"
        );
        assert_eq!(find_section(text, "## NEXT").unwrap().0, "Next");
        assert!(find_section(text, "missing").is_none());
        assert_eq!(anchor("Use `fox mcp` (stdio)"), "use-fox-mcp-stdio");
    }

    #[test]
    fn search_ranks_heading_matches_first_and_is_deterministic() {
        let hits = search(&terms("fox inspect"), Lang::En, 5);
        assert_eq!(hits.len(), 5);
        assert_eq!(hits[0].guide, "inspect", "{hits:#?}");
        let again = search(&terms("fox inspect"), Lang::En, 5);
        let key = |hits: &[Hit]| {
            hits.iter()
                .map(|hit| (hit.guide, hit.section, hit.score))
                .collect::<Vec<_>>()
        };
        assert_eq!(key(&hits), key(&again));
        assert!(search(&terms("zzzzqqqq"), Lang::Es, 5).is_empty());
        let spanish = search(&terms("diagnósticos"), Lang::Es, 3);
        assert!(!spanish.is_empty());
        assert!(
            spanish
                .iter()
                .all(|hit| hit.snippet.chars().count() <= SNIPPET + 2)
        );
    }
}
