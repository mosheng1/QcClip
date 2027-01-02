use std::collections::HashSet;

use super::super::search::{Initials, initials, syllables};

// 有界的单条记录工作集；超限条目仍按原文搜索，不会截断可搜索范围。
const MAX_TOKENS: usize = 4096;
const MAX_TEXT_BYTES: usize = 256 * 1024;

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
struct Gram {
    chars: [u32; 3],
    len: usize,
}

impl Gram {
    fn empty() -> Self {
        Self {
            chars: [0; 3],
            len: 0,
        }
    }

    fn push(mut self, character: char) -> Self {
        self.chars[self.len] = character.to_ascii_lowercase() as u32;
        self.len += 1;
        self
    }

    fn token(self) -> String {
        use std::fmt::Write;
        let mut token = String::with_capacity(1 + 6 * self.len);
        token.push('g');
        for character in &self.chars[..self.len] {
            write!(token, "{character:06x}").unwrap();
        }
        token
    }

    fn reversed(mut self) -> Self {
        self.chars[..self.len].reverse();
        self
    }
}

#[derive(Default)]
pub(super) struct Document {
    tokens: HashSet<Gram>,
    bytes: usize,
    overflow: bool,
}

impl Document {
    pub(super) fn mark_overflow(&mut self) {
        self.overflow = true;
    }

    pub(super) fn overflowed(&self) -> bool {
        self.overflow
    }

    pub(super) fn add(&mut self, bytes: &[u8]) {
        self.bytes = self.bytes.saturating_add(bytes.len());
        if self.overflow || self.bytes > MAX_TEXT_BYTES {
            self.overflow = true;
            return;
        }
        let Ok(text) = std::str::from_utf8(bytes) else {
            self.overflow = true;
            return;
        };
        let mut previous: [Initials; 2] = Default::default();
        for character in text.chars() {
            let character = character.to_ascii_lowercase();
            let current = initials(character);
            for &last in current.iter() {
                self.tokens.insert(Gram::empty().push(last));
                for &middle in previous[1].iter() {
                    self.tokens.insert(Gram::empty().push(middle).push(last));
                    for &first in previous[0].iter() {
                        self.tokens
                            .insert(Gram::empty().push(first).push(middle).push(last));
                    }
                }
            }
            previous[0] = std::mem::replace(&mut previous[1], current);
            if self.tokens.len() > MAX_TOKENS {
                self.overflow = true;
                return;
            }
        }
    }

    pub(super) fn finish(self) -> Option<String> {
        if self.overflow {
            return None;
        }
        let mut tokens = self.tokens.into_iter().collect::<Vec<_>>();
        tokens.sort_unstable();
        Some(
            tokens
                .into_iter()
                .map(Gram::token)
                .collect::<Vec<_>>()
                .join(" "),
        )
    }
}

// 枚举最多三个原文字符对应的查询前缀，状态数与整条查询的长度无关。
// 既考虑 ASCII 原文，也考虑全拼压缩、首字母、多音字和末尾部分音节。
pub(super) fn query(pattern: &str) -> Option<String> {
    if pattern.is_empty() {
        return None;
    }
    let pattern = pattern.to_ascii_lowercase();
    let mut pending = vec![(0, Gram::empty())];
    let mut visited = HashSet::new();
    let mut terms = HashSet::new();
    while let Some((offset, gram)) = pending.pop() {
        if !visited.insert((offset, gram)) {
            continue;
        }
        if gram.len == 3 || offset == pattern.len() {
            terms.insert(gram);
            continue;
        }
        let rest = &pattern[offset..];
        let character = rest.chars().next()?;
        for &initial in initials(character).iter() {
            pending.push((offset + character.len_utf8(), gram.push(initial)));
        }
        if character.is_ascii_alphabetic() {
            for &syllable in syllables() {
                if rest.starts_with(syllable) {
                    pending.push((offset + syllable.len(), gram.push(character)));
                } else if syllable.starts_with(rest) {
                    pending.push((pattern.len(), gram.push(character)));
                }
            }
        }
    }
    let mut terms = terms.into_iter().map(Gram::token).collect::<Vec<_>>();
    terms.sort_unstable();
    let mut expression = format!("({})", terms.join(" OR "));
    expression.push_str(" AND (");
    expression.push_str(&suffix_terms(&pattern).join(" OR "));
    expression.push(')');
    // 混输中的非字母必须原样出现；选最长连续片段进一步减少候选。
    if let Some(literal) = pattern
        .split(|c: char| c.is_ascii_alphabetic())
        .filter(|s| !s.is_empty())
        .max_by_key(|s| s.chars().count())
    {
        let mut grams = vec![Gram::empty()];
        for character in literal.chars().take(3) {
            grams = grams
                .into_iter()
                .flat_map(|gram| {
                    initials(character)
                        .iter()
                        .map(|&initial| gram.push(initial))
                        .collect::<Vec<_>>()
                })
                .collect();
        }
        expression.push_str(" AND (");
        expression.push_str(
            &grams
                .into_iter()
                .map(Gram::token)
                .collect::<Vec<_>>()
                .join(" OR "),
        );
        expression.push(')');
    }
    Some(expression)
}

fn suffix_terms(pattern: &str) -> Vec<String> {
    let mut pending = vec![(pattern.len(), Gram::empty())];
    let mut visited = HashSet::new();
    let mut terms = HashSet::new();
    while let Some((offset, gram)) = pending.pop() {
        if !visited.insert((offset, gram)) {
            continue;
        }
        if gram.len == 3 || offset == 0 {
            terms.insert(gram.reversed());
            continue;
        }
        let rest = &pattern[..offset];
        let character = rest.chars().next_back().unwrap();
        for &initial in initials(character).iter() {
            pending.push((offset - character.len_utf8(), gram.push(initial)));
        }
        if character.is_ascii_alphabetic() {
            for &syllable in syllables() {
                if rest.ends_with(syllable) {
                    pending.push((
                        offset - syllable.len(),
                        gram.push(syllable.as_bytes()[0] as char),
                    ));
                }
                if gram.len == 0 {
                    for len in 1..syllable.len() {
                        if rest.ends_with(&syllable[..len]) {
                            pending.push((offset - len, gram.push(syllable.as_bytes()[0] as char)));
                        }
                    }
                }
            }
        }
    }
    let mut terms = terms.into_iter().map(Gram::token).collect::<Vec<_>>();
    terms.sort_unstable();
    terms
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn document_is_bounded_and_fields_do_not_join() {
        let mut document = Document::default();
        document.add("剪".as_bytes());
        document.add("贴板".as_bytes());
        assert!(
            !document
                .finish()
                .unwrap()
                .contains(&Gram::empty().push('j').push('t').push('b').token())
        );
        let mut document = Document::default();
        document.add(&vec![b'a'; MAX_TEXT_BYTES + 1]);
        assert!(document.finish().is_none());
        let mut document = Document::default();
        document.add(b"\xff");
        assert!(document.finish().is_none());
    }
}
