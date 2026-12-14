//! iBATIS 2 / MyBatis `sqlMap` XML 的轻量解析：只取导航需要的命名空间、语句 id、
//! `resultMap` id 和 `resultMap=` 引用，并且都记住属性值在文件里的坐标。

use crate::text::Positions;
use openidea_plugin::Range;

/// iBATIS 2 的语句标签。
pub const STATEMENT_TAGS: [&str; 6] = ["select", "insert", "update", "delete", "statement", "procedure"];

/// 带名字的元素，`range` 指向名字（属性值）本身。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Named {
    pub name: String,
    pub range: Range,
}

/// 一条语句（`<select id="…">`），带 hover 需要的元信息。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Statement {
    pub name: Named,
    /// `select` / `insert` / `update` / `delete` / `statement` / `procedure`
    pub tag: String,
    /// iBATIS 2 的 `parameterClass`（MyBatis 写作 `parameterType`）。
    pub parameter_class: Option<String>,
    /// iBATIS 2 的 `resultClass`（MyBatis 写作 `resultType`）。
    pub result_class: Option<String>,
    pub result_map: Option<String>,
    /// 标签内的 SQL 原文（已去掉首尾空白）。
    pub body: String,
}

/// 一个 sqlMap XML 里我们关心的内容。
#[derive(Clone, Debug, Default)]
pub struct SqlMap {
    /// `<sqlMap namespace="…">` / `<mapper namespace="…">`
    pub namespace: Option<Named>,
    /// `<select|insert|update|delete|statement|procedure id="…">`
    pub statements: Vec<Statement>,
    /// `<resultMap id="…">`
    pub result_maps: Vec<Named>,
    /// 语句、`result`、`association`、`collection` 上的 `resultMap="…"` 引用。
    pub result_refs: Vec<Named>,
}

/// 在标签文本里找 `name="…"` / `name='…'`，返回值的字节区间（相对标签起点）。
fn attr_value(tag: &str, want: &str) -> Option<(usize, usize)> {
    let bytes = tag.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && matches!(bytes[i], b' ' | b'\t' | b'\r' | b'\n' | b'/') {
            i += 1;
        }
        let name_start = i;
        while i < bytes.len()
            && (bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'_' | b'-' | b':' | b'.'))
        {
            i += 1;
        }
        if name_start == i {
            i += 1;
            continue;
        }
        let name = &tag[name_start..i];
        while i < bytes.len() && matches!(bytes[i], b' ' | b'\t' | b'\r' | b'\n') {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] != b'=' {
            continue;
        }
        i += 1;
        while i < bytes.len() && matches!(bytes[i], b' ' | b'\t' | b'\r' | b'\n') {
            i += 1;
        }
        if i >= bytes.len() || (bytes[i] != b'"' && bytes[i] != b'\'') {
            continue;
        }
        let quote = bytes[i];
        i += 1;
        let value_start = i;
        while i < bytes.len() && bytes[i] != quote {
            i += 1;
        }
        let value_end = i;
        if name == want {
            return Some((value_start, value_end));
        }
        i += 1;
    }
    None
}

/// 语句标签的正文：到对应的结束标签为止；自闭合标签没有正文。
fn tag_body(text: &str, tag: &str, tag_end: usize) -> String {
    if text.get(..tag_end).is_some_and(|t| t.trim_end().ends_with('/')) {
        return String::new();
    }
    let from = tag_end + 1;
    let close = format!("</{tag}");
    let Some(i) = text.get(from..).and_then(|rest| rest.find(&close)) else {
        return String::new();
    };
    text.get(from..from + i).unwrap_or_default().trim().to_owned()
}

/// `<` 之后若是注释、CDATA 或处理指令，返回该段结束后的字节位置。
fn skipped_region(text: &str, start: usize) -> Option<usize> {
    let rest = text.get(start..)?;
    let (prefix, terminator) =
        if rest.starts_with("!--") {
            ("!--", "-->")
        } else if rest.starts_with("![CDATA[") {
            ("![CDATA[", "]]>")
        } else if rest.starts_with('?') {
            ("?", "?>")
        } else {
            return None;
        };
    let from = start + prefix.len();
    Some(text.get(from..).and_then(|r| r.find(terminator)).map_or(text.len(), |i| from + i + terminator.len()))
}

/// 扫一遍 XML，取出命名空间、语句 id、`resultMap` id 和引用。
pub fn parse(text: &str) -> SqlMap {
    let mut out = SqlMap::default();
    let mut positions = Positions::new(text);
    let mut at = 0;
    while let Some(i) = text[at..].find('<') {
        let start = at + i + 1;
        // 注释 / CDATA / 处理指令里出现的 `<select id="…">` 不是真正的语句：
        // 整段跳过，否则注释掉的旧语句也会变成跳转目标和补全项。
        if let Some(next) = skipped_region(text, start) {
            at = next;
            continue;
        }
        at = start;
        let name: String = text[start..].chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect();
        // 属性值里不会出现 `<`，所以一个没有 `>` 的标签到下一个 `<` 为止。
        let tag_end = text[start..].find(['<', '>']).map_or(text.len(), |i| start + i);
        let tag = &text[start..tag_end];
        let mut named = |attr: &str| -> Option<Named> {
            let (vs, ve) = attr_value(tag, attr)?;
            Some(Named { name: tag[vs..ve].to_owned(), range: positions.range(start + vs, start + ve) })
        };
        if name == "sqlMap" || name == "mapper" {
            out.namespace = named("namespace");
        } else if STATEMENT_TAGS.contains(&name.as_str()) {
            if let Some(id) = named("id") {
                let attr = |a: &str| attr_value(tag, a).map(|(s, e)| tag[s..e].to_owned());
                out.statements.push(Statement {
                    name: id,
                    tag: name.clone(),
                    parameter_class: attr("parameterClass").or_else(|| attr("parameterType")),
                    result_class: attr("resultClass").or_else(|| attr("resultType")),
                    result_map: attr("resultMap"),
                    body: tag_body(text, &name, tag_end),
                });
            }
            if let Some(r) = named("resultMap") {
                out.result_refs.push(r);
            }
        } else if name == "resultMap" {
            if let Some(id) = named("id") {
                out.result_maps.push(id);
            }
            if let Some(r) = named("resultMap") {
                out.result_refs.push(r);
            }
        } else if matches!(name.as_str(), "result" | "association" | "collection") {
            if let Some(r) = named("resultMap") {
                out.result_refs.push(r);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const XML: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE sqlMap PUBLIC "-//ibatis.apache.org//DTD SQL Map 2.0//EN" "http://ibatis.apache.org/dtd/sql-map-2.dtd">
<!--
	Table Name: T_USER
-->
<sqlMap namespace="UserMapper">
    <resultMap id="baseResult" class="java.util.HashMap">
        <result property="a" resultMap="other" />
    </resultMap>
    <select id="queryById" parameterClass="java.util.HashMap">
        select * from T_USER where a &lt; 1
    </select>
    <update id='updateById'>update T_USER set a = 1</update>
    <statement id="raw">select 1</statement>
</sqlMap>"#;

    #[test]
    fn reads_namespace_and_statement_ids() {
        let map = parse(XML);
        assert_eq!(map.namespace.as_ref().map(|n| n.name.as_str()), Some("UserMapper"));
        let ids: Vec<&str> = map.statements.iter().map(|s| s.name.name.as_str()).collect();
        assert_eq!(ids, ["queryById", "updateById", "raw"]);
        assert_eq!(map.result_maps[0].name, "baseResult");
        assert_eq!(map.result_refs[0].name, "other");
    }

    #[test]
    fn single_quoted_attributes_work() {
        let map = parse(XML);
        assert!(map.statements.iter().any(|s| s.name.name == "updateById"));
    }

    #[test]
    fn range_covers_only_the_id() {
        let map = parse(XML);
        let stmt = &map.statements[0];
        assert_eq!((stmt.name.range.start.line, stmt.name.range.start.character), (9, 16));
        assert_eq!(stmt.name.range.end.character, 16 + "queryById".len() as u32);
    }

    #[test]
    fn statement_carries_tag_attributes_and_body() {
        let map = parse(XML);
        let stmt = &map.statements[0];
        assert_eq!(stmt.tag, "select");
        assert_eq!(stmt.parameter_class.as_deref(), Some("java.util.HashMap"));
        assert!(stmt.body.starts_with("select * from T_USER"));
        assert!(stmt.body.ends_with('1'));
        assert_eq!(map.statements[2].tag, "statement");
    }

    #[test]
    fn self_closing_statement_has_no_body() {
        let map = parse(r#"<sqlMap namespace="N"><select id="a"/></sqlMap>"#);
        assert_eq!(map.statements[0].body, "");
    }

    #[test]
    fn ignores_comments_cdata_and_processing_instructions() {
        let xml = r#"<?xml version="1.0"?>
<sqlMap namespace="UserMapper">
    <!-- <select id="queryById">select 0</select> -->
    <!-- <select id="obsolete"/> -->
    <![CDATA[ <select id="insideCdata"/> ]]>
    <?target <select id="insidePi"/> ?>
    <select id="queryById">select 1</select>
</sqlMap>"#;
        let map = parse(xml);
        let ids: Vec<&str> = map.statements.iter().map(|s| s.name.name.as_str()).collect();
        assert_eq!(ids, ["queryById"], "只有真实的语句 id 应被收集");
    }

    #[test]
    fn comment_with_duplicate_id_does_not_duplicate_statements() {
        let xml = r#"<sqlMap namespace="UserMapper">
    <!-- <select id="queryById"/> -->
    <select id="queryById">select 1</select>
</sqlMap>"#;
        assert_eq!(parse(xml).statements.len(), 1);
    }

    #[test]
    fn missing_namespace_is_none() {
        let map = parse("<sqlMap><select id=\"a\"/></sqlMap>");
        assert!(map.namespace.is_none());
        assert_eq!(map.statements[0].name.name, "a");
    }
}
