use std::{ops::Range, sync::LazyLock};

use ib_matcher::{
    matcher::{IbMatcher, PinyinMatchConfig},
    pinyin::{PinyinData, PinyinNotation},
};

// 字表只初始化一次，所有搜索连接和摘要匹配器共用。
static PINYIN_DATA: LazyLock<PinyinData> = LazyLock::new(|| PinyinData::new(notations()));

fn notations() -> PinyinNotation {
    PinyinNotation::Ascii | PinyinNotation::AsciiFirstLetter
}

#[derive(Clone, Copy, Default)]
pub(super) struct Initials {
    chars: [char; 26],
    len: usize,
}

impl Initials {
    pub(super) fn iter(&self) -> std::slice::Iter<'_, char> {
        self.chars[..self.len].iter()
    }

    fn push(&mut self, character: char) {
        if !self.chars[..self.len].contains(&character) {
            self.chars[self.len] = character;
            self.len += 1;
        }
    }
}

pub(super) fn initials(character: char) -> Initials {
    let mut initials = Initials::default();
    if character.is_ascii() {
        initials.push(character.to_ascii_lowercase());
        return initials;
    }
    PINYIN_DATA.get_pinyins_and_for_each(character, |pinyin| {
        if let Some(value) = pinyin.notation(PinyinNotation::AsciiFirstLetter)
            && let Some(initial) = value.chars().next()
        {
            initials.push(initial);
        }
    });
    if initials.len == 0 {
        initials.push(character.to_ascii_lowercase());
    }
    initials
}

pub(super) fn syllables() -> &'static [&'static str] {
    static SYLLABLES: LazyLock<Vec<&'static str>> = LazyLock::new(|| {
        let mut values = PINYIN_DATA
            .iter()
            .filter_map(|pinyin| pinyin.notation(PinyinNotation::Ascii))
            .collect::<Vec<_>>();
        values.sort_unstable();
        values.dedup();
        values
    });
    &SYLLABLES
}

pub(super) struct SearchMatcher {
    literal: regex::bytes::Regex,
    pinyin: Option<IbMatcher<'static>>,
}

impl SearchMatcher {
    pub(super) fn new(pattern: &str) -> Result<Self, regex::Error> {
        let literal = regex::bytes::RegexBuilder::new(&regex::escape(pattern))
            .case_insensitive(true)
            .unicode(false)
            .build()?;
        // 无字母的中文、数字和符号查询继续使用原来的快速路径。
        let pinyin = pattern
            .bytes()
            .any(|byte| byte.is_ascii_alphabetic())
            .then(|| {
                IbMatcher::builder(pattern)
                    .pinyin(
                        PinyinMatchConfig::builder(notations())
                            .data(&PINYIN_DATA)
                            .case_insensitive(true)
                            .build(),
                    )
                    .is_pattern_partial(true)
                    .analyze(true)
                    .build()
            });
        Ok(Self { literal, pinyin })
    }

    pub(super) fn is_match(&self, bytes: &[u8]) -> bool {
        self.literal.is_match(bytes)
            || (!bytes.is_ascii()
                && self.pinyin.as_ref().is_some_and(|matcher| {
                    std::str::from_utf8(bytes).is_ok_and(|text| matcher.is_match(text))
                }))
    }

    // 返回原始 UTF-8 字节范围，拼音与原文共用摘要裁剪和高亮逻辑。
    pub(super) fn find(&self, bytes: &[u8]) -> Option<Range<usize>> {
        let literal = self.literal.find(bytes).map(|hit| hit.range());
        if bytes.is_ascii() || literal.as_ref().is_some_and(|hit| hit.start == 0) {
            return literal;
        }
        let pinyin = self.pinyin.as_ref().and_then(|matcher| {
            let text = std::str::from_utf8(bytes).ok()?;
            matcher.find(text).map(|hit| hit.start()..hit.end())
        });
        match (literal, pinyin) {
            (Some(literal), Some(pinyin)) if pinyin.start < literal.start => Some(pinyin),
            (Some(literal), _) => Some(literal),
            (None, pinyin) => pinyin,
        }
    }

    pub(super) fn find_iter<'a>(
        &'a self,
        bytes: &'a [u8],
    ) -> impl Iterator<Item = Range<usize>> + 'a {
        let mut offset = 0;
        std::iter::from_fn(move || {
            let hit = self.find(bytes.get(offset..)?)?;
            let range = hit.start + offset..hit.end + offset;
            // 搜索入口会过滤空查询；仍保证空模式不会让迭代器死循环。
            offset = if hit.is_empty() {
                bytes.len() + 1
            } else {
                range.end
            };
            Some(range)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::SearchMatcher;

    #[test]
    fn supports_full_initial_partial_and_mixed_pinyin() {
        for query in [
            "jiantieban",
            "jtb",
            "JTB",
            "JIANTIEBAN",
            "jianTB",
            "剪tb",
            "jtban",
            "jiantieb",
        ] {
            let matcher = SearchMatcher::new(query).unwrap();
            let text = "我的剪贴板记录";
            assert!(matcher.is_match(text.as_bytes()), "{query}");
            let hit = matcher.find(text.as_bytes()).unwrap();
            assert_eq!(&text[hit], "剪贴板", "{query}");
        }
        let matcher = SearchMatcher::new("qc剪tb2027").unwrap();
        assert!(matcher.is_match("QC剪贴板2027".as_bytes()));
        assert!(!matcher.is_match("QC剪贴内容板2027".as_bytes()));
    }

    #[test]
    fn supports_heteronyms_and_traditional_characters() {
        for (query, text) in [
            ("chongqing", "重庆"),
            ("zhongqing", "重庆"),
            ("yinhang", "银行"),
            ("yinxing", "银行"),
            ("jiantieban", "剪貼板"),
            ("he", "𠀀"),
        ] {
            let matcher = SearchMatcher::new(query).unwrap();
            assert!(matcher.is_match(text.as_bytes()), "{query}: {text}");
            assert_eq!(matcher.find(text.as_bytes()), Some(0..text.len()));
        }
    }

    #[test]
    fn preserves_literal_symbols_ascii_case_and_binary_matching() {
        let matcher = SearchMatcher::new(r"AbC%_\.*[x]").unwrap();
        assert!(matcher.is_match(br"abc%_\.*[x]"));
        assert!(!matcher.is_match(br"abc100\anythingx"));
        assert!(matcher.is_match(b"\xffAbC%_\\.*[x]\xfe"));
        assert!(!SearchMatcher::new("é").unwrap().is_match("É".as_bytes()));
        assert!(
            !SearchMatcher::new("café")
                .unwrap()
                .is_match("CAFÉ".as_bytes())
        );
        assert!(
            !SearchMatcher::new("nrs")
                .unwrap()
                .is_match("内容".as_bytes())
        );
        // 字表未收录的生僻字仍能按原文搜索。
        assert!(SearchMatcher::new("𠮷").unwrap().is_match("𠮷".as_bytes()));
    }

    #[test]
    fn returns_original_byte_ranges_for_repeated_and_literal_hits() {
        let matcher = SearchMatcher::new("jtb").unwrap();
        let text = "🙂剪贴板 JTB 剪貼板";
        let hits = matcher.find_iter(text.as_bytes()).collect::<Vec<_>>();
        assert_eq!(
            hits.iter()
                .map(|range| &text[range.clone()])
                .collect::<Vec<_>>(),
            ["剪贴板", "JTB", "剪貼板"]
        );
        assert_eq!(SearchMatcher::new("").unwrap().find_iter(b"abc").count(), 1);
    }
}
