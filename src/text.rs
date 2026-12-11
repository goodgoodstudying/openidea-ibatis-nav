//! 编辑器坐标（0-based 行、UTF-16 列）与字节偏移的互转。

use openidea_plugin::{Position, Range};

/// 字节偏移 → 编辑器坐标。顺序访问时是 O(1) 摊还。
pub struct Positions<'a> {
    text: &'a str,
    at: usize,
    pos: Position,
}

impl<'a> Positions<'a> {
    pub fn new(text: &'a str) -> Self {
        Positions { text, at: 0, pos: Position::new(0, 0) }
    }

    pub fn of(&mut self, at: usize) -> Position {
        let at = at.min(self.text.len());
        if at >= self.at {
            for c in self.text[self.at..at].chars() {
                if c == '\n' {
                    self.pos = Position::new(self.pos.line + 1, 0);
                } else {
                    self.pos = Position::new(self.pos.line, self.pos.character + c.len_utf16() as u32);
                }
            }
        } else {
            let back = &self.text[at..self.at];
            match back.matches('\n').count() as u32 {
                0 => self.pos = Position::new(self.pos.line, self.pos.character - utf16_len(back)),
                lines => {
                    let line_start = self.text[..at].rfind('\n').map_or(0, |i| i + 1);
                    self.pos = Position::new(self.pos.line - lines, utf16_len(&self.text[line_start..at]));
                }
            }
        }
        self.at = at;
        self.pos
    }

    pub fn range(&mut self, start: usize, end: usize) -> Range {
        Range::new(self.of(start), self.of(end))
    }
}

pub fn utf16_len(s: &str) -> u32 {
    s.chars().map(|c| c.len_utf16() as u32).sum()
}

/// `range` 是否包含位置 `p`（含两端，方便光标停在 id 末尾时也能命中）。
pub fn contains(r: Range, p: Position) -> bool {
    r.start <= p && p <= r.end
}

/// 一行文本里第 `col` 个 UTF-16 单元对应的字节偏移；列超出末行时钳到行尾。
pub fn col_to_byte(line: &str, col: u32) -> Option<usize> {
    if col == 0 {
        return Some(0);
    }
    let mut units = 0u32;
    for (i, c) in line.char_indices() {
        if units >= col {
            return Some(i);
        }
        units += c.len_utf16() as u32;
    }
    Some(line.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn positions_follow_lines_and_utf16_columns() {
        let text = "ab\n中文 x\nlast";
        let mut p = Positions::new(text);
        // "中文" 两个字符各占 1 个 UTF-16 单元
        assert_eq!(p.of(0), Position::new(0, 0));
        assert_eq!(p.of(3), Position::new(1, 0));
        assert_eq!(p.of(3 + "中文".len()), Position::new(1, 2));
        assert_eq!(p.of(text.len()), Position::new(2, 4));
        // 回退访问
        let mut back = Positions::new(text);
        back.of(text.len());
        assert_eq!(back.of(3), Position::new(1, 0));
    }

    #[test]
    fn columns_map_to_bytes() {
        assert_eq!(col_to_byte("abc", 0), Some(0));
        assert_eq!(col_to_byte("abc", 2), Some(2));
        assert_eq!(col_to_byte("abc", 99), Some(3));
        assert_eq!(col_to_byte("中文", 1), Some(3));
    }

    #[test]
    fn contains_includes_both_ends() {
        let r = Range::new(Position::new(1, 4), Position::new(1, 8));
        assert!(contains(r, Position::new(1, 4)));
        assert!(contains(r, Position::new(1, 8)));
        assert!(!contains(r, Position::new(1, 3)));
    }
}
