//! Bearer-token authentication.

/// The set of tokens the server accepts.
///
/// Only digests are kept, and comparison runs over fixed-size digests rather
/// than the tokens themselves, so a wrong guess reveals nothing through timing.
#[derive(Debug, Clone, Default)]
pub struct Auth {
    digests: Vec<[u8; 32]>,
}

impl Auth {
    pub fn new(tokens: impl IntoIterator<Item = String>) -> Self {
        let digests = tokens
            .into_iter()
            .map(|token| *blake3::hash(token.trim().as_bytes()).as_bytes())
            .collect();
        Self { digests }
    }

    /// False when the server was started without any tokens.
    pub fn is_required(&self) -> bool {
        !self.digests.is_empty()
    }

    /// Checks an `Authorization` header value.
    pub fn accepts(&self, header: Option<&str>) -> bool {
        if !self.is_required() {
            return true;
        }
        let Some(token) = header.and_then(bearer_token) else {
            return false;
        };
        let candidate = *blake3::hash(token.as_bytes()).as_bytes();
        // Check every token so the work does not depend on which one matched.
        self.digests.iter().fold(false, |matched, digest| {
            let equal = constant_time_eq(digest, &candidate);
            matched | equal
        })
    }
}

fn bearer_token(header: &str) -> Option<&str> {
    let (scheme, value) = header.split_once(' ')?;
    scheme.eq_ignore_ascii_case("Bearer").then(|| value.trim())
}

fn constant_time_eq(a: &[u8; 32], b: &[u8; 32]) -> bool {
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// A fresh token with 256 bits of entropy, printed by `--new-token`.
pub fn generate_token() -> std::io::Result<String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes)
        .map_err(|e| std::io::Error::other(format!("no source of randomness: {e}")))?;
    Ok(hex::encode(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_server_without_tokens_accepts_everyone() {
        let auth = Auth::default();
        assert!(!auth.is_required());
        assert!(auth.accepts(None));
        assert!(auth.accepts(Some("Bearer anything")));
    }

    #[test]
    fn only_configured_tokens_are_accepted() {
        let auth = Auth::new(["alpha".to_string(), "beta".to_string()]);
        assert!(auth.is_required());
        assert!(auth.accepts(Some("Bearer alpha")));
        assert!(auth.accepts(Some("bearer beta")));
        assert!(!auth.accepts(Some("Bearer gamma")));
        assert!(!auth.accepts(Some("Basic alpha")));
        assert!(!auth.accepts(Some("alpha")));
        assert!(!auth.accepts(None));
    }

    #[test]
    fn generated_tokens_are_long_and_distinct() {
        let first = generate_token().unwrap();
        let second = generate_token().unwrap();
        assert_eq!(first.len(), 64);
        assert_ne!(first, second);
    }
}
