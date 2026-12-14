//! Java 源码里的字符串字面量扫描，以及 `命名空间.语句id` 的形状判定。
//!
//! 只做「够用且不误判」的解析：跳过注释、字符字面量、文本块，其余字符串按内容原样
//! 交给 [`key_of`] 判断。

use crate::text::utf16_len;

/// Java 里的一个字符串字面量；`start`/`end` 是内容（不含引号）的字节区间。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Literal {
    pub start: usize,
    pub end: usize,
    pub text: String,
}

/// 扫出 Java 源码里的字符串字面量。
pub fn scan_literals(text: &str) -> Vec<Literal> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if bytes[i] == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            continue;
        }
        if bytes[i] == b'\'' {
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'\\' {
                    i += 2;
                    continue;
                }
                if bytes[i] == b'\'' {
                    i += 1;
                    break;
                }
                i += 1;
            }
            continue;
        }
        if bytes[i] == b'"' {
            // 文本块：整段跳过，不做 key 解析。整段按**字节**比较三引号，
            // 不能写 `text[i..]`：文本块内容可能是中文等宽字符，i 会落在
            // 字符中间，切片直接 panic（并让整个 provider trap）。
            if bytes[i..].starts_with(b"\"\"\"") {
                i += 3;
                while i + 3 <= bytes.len() && &bytes[i..i + 3] != b"\"\"\"" {
                    i += 1;
                }
                i = (i + 3).min(bytes.len());
                continue;
            }
            let start = i + 1;
            i = start;
            while i < bytes.len() {
                match bytes[i] {
                    b'\\' => i += 2,
                    b'"' | b'\n' => break,
                    _ => i += 1,
                }
            }
            let end = floor_boundary(text, i.min(bytes.len()));
            out.push(Literal { start, end, text: text[start..end].to_owned() });
            if i < bytes.len() && bytes[i] == b'"' {
                i += 1;
            }
            continue;
        }
        i += 1;
    }
    out
}

/// 不大于 `at` 的最近字符边界：`str` 切片必须落在边界上。
fn floor_boundary(text: &str, at: usize) -> usize {
    let mut at = at.min(text.len());
    while at > 0 && !text.is_char_boundary(at) {
        at -= 1;
    }
    at
}

/// 把 `"NS." + "id"`、`"NS." +\n  "id"` 这类相邻字面量拼成一个 key。
///
/// 返回的 `start`/`end` 覆盖整个拼接表达式的内容区间，光标落在任意一段上都算命中。
pub fn scan_merged(text: &str) -> Vec<Literal> {
    let raw = scan_literals(text);
    let mut out: Vec<Literal> = Vec::with_capacity(raw.len());
    let mut iter = raw.into_iter().peekable();
    while let Some(mut lit) = iter.next() {
        while let Some(next) = iter.peek() {
            match text.get(lit.end..next.start) {
                Some(gap) if joins(gap) => {
                    lit.text.push_str(&next.text);
                    lit.end = next.end;
                    iter.next();
                }
                _ => break,
            }
        }
        out.push(lit);
    }
    out
}

/// 两个字面量之间的空隙是否只是一个 `+`（允许换行和空白）。
fn joins(gap: &str) -> bool {
    let Some(rest) = gap.strip_prefix('"') else {
        return false;
    };
    let Some(mid) = rest.strip_suffix('"') else {
        return false;
    };
    mid.matches('+').count() == 1 && mid.chars().all(|c| c == '+' || c.is_whitespace())
}

/// `命名空间.语句id` 拆成两段；不符合这个形状的字面量（路径、类名、URL…）直接丢掉。
pub fn key_of(literal: &str) -> Option<(&str, &str)> {
    let (ns, id) = literal.rsplit_once('.')?;
    if !is_namespace(ns) || !is_plain_ident(id) {
        return None;
    }
    Some((ns, id))
}

/// 命名空间：允许 `UserMapper` 这种短名，也允许 `com.acme.Foo` 这类全限定名。
pub fn is_namespace(ns: &str) -> bool {
    !ns.is_empty() && ns.split('.').all(is_plain_ident)
}

pub fn is_plain_ident(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '$')
}

/// 命中文本形如 `"命名空间.语句id"` 时，取出 id 与它的 UTF-16 列区间。
///
/// `col` 是引号所在的列（文本搜索的命中起点）。
pub fn id_at(ns: &str, line_text: &str, byte: usize) -> Option<(String, u32)> {
    let head = line_text.get(..byte)?;
    let rest = line_text.get(byte..)?.strip_prefix(format!("\"{ns}.").as_str())?;
    let id: String = rest.chars().take_while(|c| c.is_alphanumeric() || *c == '_' || *c == '$').collect();
    if id.is_empty() {
        return None;
    }
    let col = utf16_len(head) + 1 + utf16_len(ns) + 1;
    Some((id, col))
}

#[cfg(test)]
mod tests {
    use super::*;

    const JAVA: &str = r#"
public class S {
    // dao.query("A.inComment", m);
    /* dao.query("A.inBlock", m); */
    char c = '"';
    String tb = """
        dao.query("A.inTextBlock", m);
        """;
    void f() {
        dao.queryAll("UserMapper.queryById", map);
        String path = "/WEB-INF/DZ/CR/x.xml";
        Class<?> k = Class.forName("java.util.HashMap");
    }
}
"#;

    #[test]
    fn skips_comments_char_literals_and_text_blocks() {
        let texts: Vec<String> = scan_literals(JAVA).into_iter().map(|l| l.text).collect();
        assert!(texts.iter().any(|t| t == "UserMapper.queryById"));
        assert!(texts.iter().any(|t| t == "/WEB-INF/DZ/CR/x.xml"));
        assert!(!texts.iter().any(|t| t.contains("inComment")));
        assert!(!texts.iter().any(|t| t.contains("inBlock")));
        assert!(!texts.iter().any(|t| t.contains("inTextBlock")));
    }

    #[test]
    fn keeps_only_namespace_like_keys() {
        assert_eq!(key_of("UserMapper.queryById"), Some(("UserMapper", "queryById")));
        assert_eq!(key_of("com.acme.Mapper.list"), Some(("com.acme.Mapper", "list")));
        assert_eq!(key_of("java.util.HashMap"), Some(("java.util", "HashMap")));
        assert_eq!(key_of("/WEB-INF/x.xml"), None);
        assert_eq!(key_of("jdbc:dm://host:5236"), None);
        assert_eq!(key_of("noDot"), None);
        assert_eq!(key_of("a."), None);
        assert_eq!(key_of(".b"), None);
    }

    #[test]
    fn text_block_with_unicode_does_not_panic() {
        // 回归：文本块里有中文时，旧的按字节切片会在多字节字符中间 panic。
        let java = "class T {\n    String sql = \"\"\"\n        中文与 emoji 😀\n        \"\"\";\n    void f() { dao.queryAll(\"UserMapper.queryById\", map); }\n}\n";
        let texts: Vec<String> = scan_literals(java).into_iter().map(|l| l.text).collect();
        assert!(texts.iter().any(|t| t == "UserMapper.queryById"), "got {texts:?}");
        assert!(!texts.iter().any(|t| t.contains("中文")), "文本块内容不应被当作字面量");
    }

    #[test]
    fn unterminated_text_block_is_safe() {
        let java = "class T { String s = \"\"\" 中文未闭合";
        let _ = scan_literals(java);
    }

    #[test]
    fn merges_concatenated_literals() {
        let java = r#"class T {
    void f() {
        dao.queryAll("UserMapper." + "queryById", map);
        dao.queryAll("UserMapper."
                + "queryById", map);
        dao.queryAll("UserMapper." + suffix, map);
        dao.queryAll("a" + "b" + "c", map);
    }
}"#;
        let texts: Vec<String> = scan_merged(java).into_iter().map(|l| l.text).collect();
        assert!(texts.contains(&"UserMapper.queryById".to_owned()), "got {texts:?}");
        assert!(texts.contains(&"abc".to_owned()));
        // `+ suffix` 不是字面量：前半段保持原样，不与后面的字面量拼接
        assert_eq!(texts.iter().filter(|t| t.as_str() == "UserMapper.").count(), 1, "got {texts:?}");
        // 单字面量时不应改变结果
        assert_eq!(scan_merged(JAVA).len(), scan_literals(JAVA).len());
    }

    #[test]
    fn locates_id_inside_a_match() {
        let line = r#"        dao.queryAll("UserMapper.queryById", map);"#;
        let byte = line.find('"').unwrap();
        let (id, col) = id_at("UserMapper", line, byte).unwrap();
        assert_eq!(id, "queryById");
        assert_eq!(col, byte as u32 + 1 + "UserMapper".len() as u32 + 1);
    }
}
