use std::fs::File;
use std::io::{BufRead, BufReader, Read};
use std::path::Path;

use anyhow::Result;
use ignore::WalkBuilder;
use nucleo_matcher::pattern::{CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config, Matcher, Utf32Str};
use regex::RegexBuilder;

const MAX_SEARCH_FILE_BYTES: u64 = 2 * 1024 * 1024;
const MAX_TOTAL_MATCHES: usize = 2000;

#[derive(Debug, Clone)]
pub struct SearchParams {
    pub query: String,
    pub case_sensitive: bool,
    pub use_regex: bool,
    pub include_glob: String,
}

impl Default for SearchParams {
    fn default() -> Self {
        Self {
            query: String::new(),
            case_sensitive: false,
            use_regex: false,
            include_glob: String::new(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct TextMatch {
    pub line_number: usize,
    pub line_text: String,
    pub match_start: usize,
    pub match_end: usize,
}

#[derive(Debug, Clone)]
pub struct FileSearchGroup {
    pub rel_path: String,
    pub matches: Vec<TextMatch>,
}

#[derive(Debug, Clone, Default)]
pub struct SearchResults {
    pub groups: Vec<FileSearchGroup>,
    pub total_matches: usize,
    pub files_searched: usize,
    pub truncated: bool,
}

#[derive(Debug, Clone)]
pub struct FuzzyFileMatch {
    pub rel_path: String,
    pub score: u32,
}

/// Collects project file paths respecting `.gitignore` and skipping `.git`.
pub fn collect_project_files(root: &Path, max_files: usize) -> Vec<String> {
    let mut files = Vec::new();
    let walker = WalkBuilder::new(root)
        .hidden(false)
        .filter_entry(|e| e.file_name() != ".git")
        .build();

    for entry in walker.flatten() {
        if entry.file_type().map(|t| t.is_file()).unwrap_or(false) {
            if let Ok(rel) = entry.path().strip_prefix(root) {
                files.push(rel.to_string_lossy().replace('\\', "/"));
                if files.len() >= max_files {
                    break;
                }
            }
        }
    }
    files.sort();
    files
}

/// Fuzzy-matches file paths for Ctrl+P quick file opening.
pub fn fuzzy_match_files(query: &str, files: &[String], limit: usize) -> Vec<FuzzyFileMatch> {
    let q = query.trim();
    if q.is_empty() {
        return files
            .iter()
            .take(limit)
            .map(|p| FuzzyFileMatch {
                rel_path: p.clone(),
                score: 0,
            })
            .collect();
    }

    let mut matcher = Matcher::new(Config::DEFAULT.match_paths());
    let pattern = Pattern::parse(q, CaseMatching::Smart, Normalization::Smart);
    let mut buf = Vec::new();
    let mut scored = Vec::new();

    for path in files {
        buf.clear();
        let hay = Utf32Str::new(path, &mut buf);
        if let Some(score) = pattern.score(hay, &mut matcher) {
            scored.push(FuzzyFileMatch {
                rel_path: path.clone(),
                score,
            });
        }
    }

    scored.sort_by(|a, b| {
        b.score
            .cmp(&a.score)
            .then_with(|| a.rel_path.len().cmp(&b.rel_path.len()))
            .then_with(|| a.rel_path.cmp(&b.rel_path))
    });
    scored.truncate(limit);
    scored
}

/// Fast `.gitignore`-aware text/regex search across project files.
pub fn search_text(root: &Path, params: &SearchParams) -> Result<SearchResults> {
    let query = params.query.trim();
    if query.is_empty() {
        return Ok(SearchResults::default());
    }

    let pattern_str = if params.use_regex {
        query.to_string()
    } else {
        regex::escape(query)
    };

    let re = RegexBuilder::new(&pattern_str)
        .case_insensitive(!params.case_sensitive)
        .build()?;

    let include_filters: Vec<String> = params
        .include_glob
        .split(',')
        .map(|s| s.trim().trim_start_matches('*').to_lowercase())
        .filter(|s| !s.is_empty())
        .collect();

    let walker = WalkBuilder::new(root)
        .hidden(false)
        .filter_entry(|e| e.file_name() != ".git")
        .build();

    let mut results = SearchResults::default();

    for entry in walker.flatten() {
        if !entry.file_type().map(|t| t.is_file()).unwrap_or(false) {
            continue;
        }
        let path = entry.path();
        let rel = match path.strip_prefix(root) {
            Ok(r) => r.to_string_lossy().replace('\\', "/"),
            Err(_) => continue,
        };

        if !include_filters.is_empty() {
            let rel_lower = rel.to_lowercase();
            if !include_filters.iter().any(|f| rel_lower.contains(f)) {
                continue;
            }
        }

        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if meta.len() > MAX_SEARCH_FILE_BYTES {
            continue;
        }

        let Ok(mut file) = File::open(path) else {
            continue;
        };
        let mut probe = [0u8; 4096];
        let Ok(n) = file.read(&mut probe) else {
            continue;
        };
        if probe[..n].contains(&0) {
            continue;
        }

        // Re-open or rewind for buffered line scan.
        let Ok(file) = File::open(path) else {
            continue;
        };
        results.files_searched += 1;

        let mut reader = BufReader::new(file);
        let mut line_buf = Vec::new();
        let mut line_number = 0usize;
        let mut file_matches = Vec::new();

        loop {
            line_buf.clear();
            let Ok(read_bytes) = reader.read_until(b'\n', &mut line_buf) else {
                break;
            };
            if read_bytes == 0 {
                break;
            }
            line_number += 1;

            let line = String::from_utf8_lossy(&line_buf);
            let trimmed = line.trim_end_matches(&['\r', '\n'][..]);
            if let Some(m) = re.find(trimmed) {
                file_matches.push(TextMatch {
                    line_number,
                    line_text: truncate_line(trimmed, 240),
                    match_start: m.start(),
                    match_end: m.end(),
                });
                results.total_matches += 1;
                if results.total_matches >= MAX_TOTAL_MATCHES {
                    results.truncated = true;
                    break;
                }
            }
        }

        if !file_matches.is_empty() {
            results.groups.push(FileSearchGroup {
                rel_path: rel,
                matches: file_matches,
            });
        }

        if results.truncated {
            break;
        }
    }

    Ok(results)
}

fn truncate_line(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max_chars).collect();
        out.push_str("...");
        out
    }
}
