//! Glob patterns for `--exclude` and `--include`.
//!
//! Supports `?`, `*` (within one path segment) and `**` (across segments).
//! A pattern containing no `/` is matched against the file name alone, so
//! `--exclude '*.tmp'` and `--exclude node_modules` behave the way people
//! expect from `.gitignore`.

#[derive(Debug, Clone, PartialEq, Eq)]
enum Segment {
    /// `**`
    AnyDepth,
    Glob(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pattern {
    segments: Vec<Segment>,
    /// Patterns written with a `/` are matched against the whole relative path.
    anchored: bool,
    source: String,
}

impl Pattern {
    pub fn new(pattern: &str) -> Self {
        let trimmed = pattern.trim_end_matches('/');
        let anchored = trimmed.contains('/');
        let segments = trimmed
            .trim_start_matches('/')
            .split('/')
            .filter(|s| !s.is_empty() && *s != ".")
            .map(|s| if s == "**" { Segment::AnyDepth } else { Segment::Glob(s.to_string()) })
            .collect();
        Self { segments, anchored, source: pattern.to_string() }
    }

    /// `path` is a `/`-separated path relative to the snapshot root.
    pub fn matches(&self, path: &str) -> bool {
        if self.segments.is_empty() {
            return false;
        }
        if self.anchored {
            let parts: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
            match_segments(&self.segments, &parts)
        } else {
            let name = path.rsplit('/').next().unwrap_or(path);
            match &self.segments[0] {
                Segment::AnyDepth => true,
                Segment::Glob(glob) => match_glob(glob, name),
            }
        }
    }

    pub fn source(&self) -> &str {
        &self.source
    }
}

/// A set of patterns; matches when any member matches.
#[derive(Debug, Clone, Default)]
pub struct PatternSet {
    patterns: Vec<Pattern>,
}

impl PatternSet {
    pub fn new<I, S>(patterns: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        Self { patterns: patterns.into_iter().map(|p| Pattern::new(p.as_ref())).collect() }
    }

    pub fn is_empty(&self) -> bool {
        self.patterns.is_empty()
    }

    pub fn matches(&self, path: &str) -> bool {
        self.patterns.iter().any(|p| p.matches(path))
    }

    /// Whether the path or a directory above it matches: naming a directory
    /// means everything in it.
    pub fn covers(&self, path: &str) -> bool {
        self.matches(path) || path.match_indices('/').any(|(end, _)| self.matches(&path[..end]))
    }
}

fn match_segments(segments: &[Segment], parts: &[&str]) -> bool {
    match segments.first() {
        None => parts.is_empty(),
        Some(Segment::AnyDepth) => {
            // `**` swallows zero or more path components.
            (0..=parts.len()).any(|skip| match_segments(&segments[1..], &parts[skip..]))
        }
        Some(Segment::Glob(glob)) => match parts.first() {
            Some(part) if match_glob(glob, part) => match_segments(&segments[1..], &parts[1..]),
            _ => false,
        },
    }
}

/// Wildcard match within a single path segment: `*` matches any run of
/// characters, `?` exactly one.
fn match_glob(pattern: &str, text: &str) -> bool {
    let pattern: Vec<char> = pattern.chars().collect();
    let text: Vec<char> = text.chars().collect();

    let (mut p, mut t) = (0usize, 0usize);
    // Where to resume if the current `*` turns out to have matched too little.
    let mut star: Option<(usize, usize)> = None;

    while t < text.len() {
        // First, since a `*` in the text must not use up the one in the pattern.
        if p < pattern.len() && pattern[p] == '*' {
            star = Some((p, t));
            p += 1;
        } else if p < pattern.len() && (pattern[p] == '?' || pattern[p] == text[t]) {
            p += 1;
            t += 1;
        } else if let Some((star_p, star_t)) = star {
            p = star_p + 1;
            t = star_t + 1;
            star = Some((star_p, star_t + 1));
        } else {
            return false;
        }
    }
    pattern[p..].iter().all(|c| *c == '*')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bare_patterns_match_file_names_at_any_depth() {
        let set = PatternSet::new(["*.tmp", "node_modules"]);
        assert!(set.matches("scratch.tmp"));
        assert!(set.matches("deep/inside/scratch.tmp"));
        assert!(set.matches("src/node_modules"));
        assert!(!set.matches("scratch.tmpx"));
        assert!(!set.matches("src/lib.rs"));
    }

    #[test]
    fn anchored_patterns_match_from_the_root() {
        let pattern = Pattern::new("build/*.o");
        assert!(pattern.matches("build/main.o"));
        assert!(!pattern.matches("src/build/main.o"));
        assert!(!pattern.matches("build/nested/main.o"));
    }

    #[test]
    fn double_star_spans_directories() {
        let pattern = Pattern::new("src/**/tests");
        assert!(pattern.matches("src/tests"));
        assert!(pattern.matches("src/a/tests"));
        assert!(pattern.matches("src/a/b/c/tests"));
        assert!(!pattern.matches("other/a/tests"));
    }

    #[test]
    fn question_mark_matches_exactly_one_character() {
        let pattern = Pattern::new("log?.txt");
        assert!(pattern.matches("log1.txt"));
        assert!(!pattern.matches("log.txt"));
        assert!(!pattern.matches("log12.txt"));
    }

    #[test]
    fn multiple_stars_backtrack_correctly() {
        assert!(match_glob("*a*b*c", "xxayybzzc"));
        assert!(!match_glob("*a*b*c", "xxayybzz"));
        assert!(match_glob("*", ""));
        assert!(match_glob("**", "anything"));
    }

    #[test]
    fn trailing_slash_means_the_directory_itself() {
        let pattern = Pattern::new("cache/");
        assert!(pattern.matches("cache"));
        assert!(pattern.matches("a/cache"));
    }

    #[test]
    fn an_empty_set_matches_nothing() {
        let set = PatternSet::default();
        assert!(!set.matches("anything"));
        assert!(set.is_empty());
    }
}
