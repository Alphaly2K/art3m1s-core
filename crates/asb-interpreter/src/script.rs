//! 脚本解析与表示
//!
//! 解析 ASB 脚本文本，生成可执行的指令序列。
//! 解析前先经过预处理器（&autoinsert / &linetag / &scpsupport，见
//! [`preprocess`] 模块），预处理保持行号一一对应。

mod binary;
pub mod preprocess;

use crate::error::{Error, Result};
use std::collections::HashMap;

pub use preprocess::TagIni;

/// 单条指令
#[derive(Debug, Clone)]
pub struct Instruction {
    /// 标签名
    pub tag: String,
    /// 参数键值对
    pub params: HashMap<String, String>,
    /// 原始行号
    pub line: usize,
}

impl Instruction {
    /// 获取参数值
    pub fn get(&self, key: &str) -> Option<&str> {
        self.params.get(key).map(|s| s.as_str())
    }

    /// 获取参数值，如果不存在则返回默认值
    pub fn get_or<'a>(&'a self, key: &str, default: &'a str) -> &'a str {
        self.params.get(key).map(|s| s.as_str()).unwrap_or(default)
    }

    /// 获取无键参数（第一个参数或 key 为 "0" 的参数）
    pub fn get_default(&self) -> Option<&str> {
        self.params
            .get("0")
            .or(self.params.values().next())
            .map(|s| s.as_str())
    }

    /// 检查是否有某个参数
    pub fn has(&self, key: &str) -> bool {
        self.params.contains_key(key)
    }
}

/// 解析后的脚本
#[derive(Debug, Clone)]
pub struct Script {
    /// 脚本名称
    pub name: String,
    /// 标签名到行号的映射
    pub labels: HashMap<String, usize>,
    /// 指令序列
    pub instructions: Vec<Instruction>,
}

impl Script {
    /// 从文本解析脚本
    ///
    /// 若脚本包含预处理指令（[&autoinsert]/[&linetag]/[&scpsupport]），
    /// 先经预处理管线变换（引用全局注册的 tag.ini，见
    /// [`preprocess::install_tag_ini`]），再解析。预处理是「一行进一行出」，
    /// 指令行号不受影响。
    pub fn parse(name: &str, content: &str) -> Result<Self> {
        let content = strip_block_comments(content);
        let content = content.as_ref();
        // 快路径：预处理指令都以 "[&" 开头，全文没有就跳过整条管线
        if !content.contains("[&") {
            return Self::parse_preprocessed(name, content);
        }
        let pre = preprocess::with_global_tag_ini(|ini| preprocess::preprocess(content, ini));
        Self::parse_preprocessed(name, &pre)
    }

    /// 从文本解析脚本，显式指定 tag.ini（绕开全局注册表；测试/宿主定制用）
    pub fn parse_with_tag_ini(name: &str, content: &str, tag_ini: Option<&TagIni>) -> Result<Self> {
        let content = strip_block_comments(content);
        let content = content.as_ref();
        if !content.contains("[&") {
            return Self::parse_preprocessed(name, content);
        }
        let pre = preprocess::preprocess(content, tag_ini);
        Self::parse_preprocessed(name, &pre)
    }

    /// 解析已完成预处理的脚本文本
    fn parse_preprocessed(name: &str, content: &str) -> Result<Self> {
        let content = strip_block_comments(content);
        let mut labels = HashMap::new();
        let mut instructions = Vec::new();

        let lines: Vec<&str> = content.lines().collect();
        let mut line_idx = 0;

        'lines: while line_idx < lines.len() {
            let line = lines[line_idx].trim();
            let line_num = line_idx + 1;

            // 跳过空行
            if line.is_empty() {
                line_idx += 1;
                continue;
            }

            // 跳过注释行（以 // 或 ; 开头）
            if line.starts_with("//") || line.starts_with(';') {
                line_idx += 1;
                continue;
            }

            // 标签定义 (*labelname)
            if let Some(label_name) = line.strip_prefix('*') {
                let label_name = label_name.trim().to_string();
                if !label_name.is_empty() {
                    labels.insert(label_name, instructions.len());
                }
                line_idx += 1;
                continue;
            }

            // 指令解析 - 一行中可能混合多个标签与剧情文本段
            // 预处理器注入的 [onlinehead]text[onlineend] 也依赖此规则。
            if line.contains('[') {
                let mut segments = split_line_segments(line);
                let mut wrapped = false;
                if let [LineSegment::Text(text)] = segments.as_slice()
                    && let Some(open) = text.strip_prefix('[')
                    && let Some((end, tag, rest)) = wrapped_tag(open, &lines[line_idx + 1..])
                {
                    line_idx += end + 1;
                    wrapped = true;
                    segments = vec![LineSegment::Tag(tag)];
                    segments.extend(split_line_segments(rest));
                }

                for (index, segment) in segments.iter().enumerate() {
                    let line_num = if wrapped && index != 0 {
                        line_idx + 1
                    } else {
                        line_num
                    };
                    let inner = match segment {
                        LineSegment::Tag(inner) => inner.as_str(),
                        LineSegment::Text(text) => {
                            let text = text.trim();
                            if text.is_empty() {
                                continue;
                            }
                            // 标签后的行内注释：// 起到行尾，剩余段全部丢弃
                            // （保持旧解析器对尾随注释不产出文本的行为）
                            if text.starts_with("//") {
                                break;
                            }
                            push_text_segment(&mut instructions, text, line_num);
                            continue;
                        }
                    };

                    // 检查是否是 [lua] 块开始
                    if inner.trim() == "lua" {
                        // 收集直到 [/lua] 的所有行作为 Lua 代码
                        let mut lua_code = String::new();
                        line_idx += 1;
                        let mut found_end = false;

                        while line_idx < lines.len() {
                            let lua_line = lines[line_idx].trim();
                            if lua_line == "[/lua]" {
                                found_end = true;
                                line_idx += 1;
                                break;
                            }
                            if !lua_code.is_empty() {
                                lua_code.push('\n');
                            }
                            lua_code.push_str(lines[line_idx]);
                            line_idx += 1;
                        }

                        if !found_end {
                            return Err(Error::ParseError {
                                line: line_num,
                                message: "未找到 [/lua] 结束标记".to_string(),
                            });
                        }

                        // 创建特殊的 Lua 块指令
                        let mut params = HashMap::new();
                        params.insert("code".to_string(), lua_code);
                        instructions.push(Instruction {
                            tag: "__lua_block".to_string(),
                            params,
                            line: line_num,
                        });
                        // line_idx 已指向 [/lua] 的下一行，直接进入外层循环下一轮，
                        // 不能再走末尾的统一 +1，否则会吞掉 [/lua] 紧邻的下一行。
                        continue 'lines;
                    }

                    match parse_instruction(inner, line_num) {
                        Ok(instruction) => {
                            instructions.push(instruction);
                        }
                        Err(e) => {
                            return Err(Error::ParseError {
                                line: line_num,
                                message: e.to_string(),
                            });
                        }
                    }
                }
                line_idx += 1;
                continue;
            }

            push_text_segment(&mut instructions, line, line_num);
            line_idx += 1;
        }

        Ok(Script {
            name: name.to_string(),
            labels,
            instructions,
        })
    }

    /// 获取标签对应的行号
    ///
    /// label 为空串表示「文件开头」：jump/call 标签的 label 参数缺省时应跳到
    /// 文件开头（docs/tag/script/jump.md：label 缺省=默认为文件开头）。统一在
    /// 此处兜底，使同文件跳转、跨文件跳转与调用栈路径共享同一缺省语义。
    pub fn get_label_line(&self, label: &str) -> Option<usize> {
        if label.is_empty() {
            return Some(0);
        }
        self.labels.get(label).copied()
    }

    /// 获取指令
    pub fn get_instruction(&self, line: usize) -> Option<&Instruction> {
        self.instructions.get(line)
    }

    /// 获取指令数量
    pub fn len(&self) -> usize {
        self.instructions.len()
    }

    /// 是否为空
    pub fn is_empty(&self) -> bool {
        self.instructions.is_empty()
    }
}

/// 一行文本的组成段：标签或剧情文本
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum LineSegment {
    /// 标签内容（不含外层 `[` 和 `]`）
    Tag(String),
    /// 标签之外的剧情文本
    Text(String),
}

/// 把一行文本按出现顺序切分成标签段与文本段（支持一行多个标签、
/// 文本与标签混排）。
///
/// 例如: `[onlinehead]「ぷるぷる」@[rp]` ->
/// `[Tag("onlinehead"), Text("「ぷるぷる」@"), Tag("rp")]`
///
/// 标签内的双引号字符串里允许出现 `[`/`]` 而不闭合标签（&autoinsert 的
/// command 参数「可以包含括号」，见 docs/tag/preprocessor/autoinsert.md）。
/// 行尾未闭合的 `[...` 按文本处理（旧实现直接丢弃，这里保守地保留为文本）。
pub(crate) fn split_line_segments(line: &str) -> Vec<LineSegment> {
    let mut segments = Vec::new();
    let mut current = String::new();
    let mut in_tag = false;
    let mut in_quote = false; // 仅在标签内部有效

    for ch in line.chars() {
        match ch {
            '"' if in_tag => {
                in_quote = !in_quote;
                current.push(ch);
            }
            '[' if !in_tag => {
                if !current.is_empty() {
                    segments.push(LineSegment::Text(std::mem::take(&mut current)));
                }
                in_tag = true;
            }
            ']' if in_tag && !in_quote => {
                segments.push(LineSegment::Tag(std::mem::take(&mut current)));
                in_tag = false;
            }
            _ => current.push(ch),
        }
    }

    if !current.is_empty() {
        if in_tag {
            // 未闭合的 '['：还原括号，按文本保留
            current.insert(0, '[');
        }
        segments.push(LineSegment::Text(current));
    }

    segments
}

fn push_text_segment(instructions: &mut Vec<Instruction>, text: &str, line: usize) {
    let before_wait = text.strip_suffix('@');
    let text = before_wait.unwrap_or(text);
    if !text.is_empty() {
        instructions.push(Instruction {
            tag: "__text".into(),
            params: HashMap::from([("text".into(), text.into())]),
            line,
        });
    }
    if before_wait.is_some() {
        instructions.push(Instruction {
            tag: "@".into(),
            params: HashMap::new(),
            line,
        });
    }
}

fn wrapped_tag<'a>(open: &str, remaining: &[&'a str]) -> Option<(usize, String, &'a str)> {
    let mut tag = open.to_owned();
    let mut quoted = open.matches('"').count() % 2 != 0;
    for (offset, line) in remaining.iter().enumerate() {
        let line = line.trim();
        // Keep an unmatched bracket as text unless the following lines look
        // like parameter assignments or close the current tag.
        if !quoted && !line.is_empty() && !line.starts_with(']') && !line.contains('=') {
            return None;
        }
        tag.push('\n');
        for (index, ch) in line.char_indices() {
            match ch {
                '"' => quoted = !quoted,
                '[' if !quoted => return None,
                ']' if !quoted => return Some((offset, tag, &line[index + 1..])),
                _ => {}
            }
            tag.push(ch);
        }
    }
    None
}

/// 解析指令内容
fn parse_instruction(content: &str, line: usize) -> Result<Instruction> {
    let content = content.trim();

    if content.is_empty() {
        return Err(Error::ParseError {
            line,
            message: "空指令".to_string(),
        });
    }

    // 分割标签名和参数
    let mut parts = content.splitn(2, char::is_whitespace);
    let tag = parts.next().unwrap().trim().to_string();
    let params_str = parts.next().unwrap_or("").trim();

    let params = parse_params(params_str, line)?;

    Ok(Instruction { tag, params, line })
}

/// 解析参数字符串
fn parse_params(params_str: &str, line: usize) -> Result<HashMap<String, String>> {
    let mut params = HashMap::new();
    let mut chars = params_str.chars().peekable();
    let mut param_index = 0;

    while chars.peek().is_some() {
        // 跳过空白
        while chars.peek().map(|c| c.is_whitespace()).unwrap_or(false) {
            chars.next();
        }

        if chars.peek().is_none() {
            break;
        }

        // 读取键
        let mut key = String::new();
        while let Some(&c) = chars.peek() {
            if c == '=' || c.is_whitespace() {
                break;
            }
            key.push(chars.next().unwrap());
        }

        if key.is_empty() {
            break;
        }

        // 跳过空白
        while chars.peek().map(|c| c.is_whitespace()).unwrap_or(false) {
            chars.next();
        }

        // 检查是否有 =
        if chars.peek() != Some(&'=') {
            // 无值参数，使用索引作为键
            params.insert(param_index.to_string(), key);
            param_index += 1;
            continue;
        }

        // 消耗 =
        chars.next();

        // 跳过空白
        while chars.peek().map(|c| c.is_whitespace()).unwrap_or(false) {
            chars.next();
        }

        // 读取值
        let value = if chars.peek() == Some(&'"') {
            // 引号包裹的值
            chars.next(); // 消耗开头的引号
            let mut value = String::new();
            loop {
                match chars.next() {
                    Some('"') => break,
                    Some(c) => value.push(c),
                    None => {
                        return Err(Error::ParseError {
                            line,
                            message: "未闭合的引号".to_string(),
                        });
                    }
                }
            }
            value
        } else {
            // 无引号的值
            let mut value = String::new();
            // Artemis 表达式通常以 `$` 开头，且合法地包含空格（例如
            // `$t.lydialog.id + '.999'`）。普通未加引号参数仍按空白分隔，
            // 避免把后续的位置参数误并入当前值。
            let expression_value = chars.peek() == Some(&'$');
            while let Some(&c) = chars.peek() {
                if c.is_whitespace() {
                    if !expression_value {
                        break;
                    }
                    // 参数值中的空格是合法的（最重要的是未加双引号的表达式，
                    // 如 `$t.lydialog.id + '.999'`）。只有当空白之后紧跟着
                    // 一个新的 `key=` 参数时，才把它视为当前值的边界。
                    let mut lookahead = chars.clone();
                    while lookahead
                        .peek()
                        .map(|next| next.is_whitespace())
                        .unwrap_or(false)
                    {
                        lookahead.next();
                    }
                    let mut next_key = false;
                    let mut key_chars = 0usize;
                    while let Some(&next) = lookahead.peek() {
                        if next == '=' {
                            next_key = key_chars > 0;
                            break;
                        }
                        if next.is_whitespace() {
                            break;
                        }
                        key_chars += 1;
                        lookahead.next();
                    }
                    if next_key {
                        break;
                    }
                }
                value.push(chars.next().unwrap());
            }
            value
        };

        // 如果键是数字，转换为索引格式
        if key.chars().all(|c| c.is_ascii_digit()) {
            params.insert(key, value);
        } else {
            params.insert(key, value);
        }

        param_index += 1;
    }

    Ok(params)
}

/// 去掉 Artemis 脚本的 `/* … */` 块注释，保留换行以维持行号。
///
/// 注释块外的内容原样输出；整块注释变成空行，解析器随即跳过。`[lua]` 块内
/// 是真正的 Lua 源码，可能与注释语法无关（例如字符串里出现 `/*`），因此
/// 这些区域不做剥离。`//` 行注释交给解析器自己处理，这里不碰。
fn strip_block_comments(content: &str) -> std::borrow::Cow<'_, str> {
    if !content.contains("/*") {
        return std::borrow::Cow::Borrowed(content);
    }
    let mut out = String::with_capacity(content.len());
    let mut in_comment = false;
    let mut in_lua = false;
    for (index, line) in content.lines().enumerate() {
        if index != 0 {
            out.push('\n');
        }
        let trimmed = line.trim_start();
        if in_lua {
            out.push_str(line);
            if trimmed.trim_end() == "[/lua]" {
                in_lua = false;
            }
            continue;
        }
        if in_comment {
            // 注释块结束标记之后的同行内容照常参与解析
            if let Some((_, rest)) = line.split_once("*/") {
                in_comment = false;
                out.push_str(rest);
            }
            continue;
        }
        if trimmed.trim_end() == "[lua]" {
            in_lua = true;
            out.push_str(line);
            continue;
        }
        if trimmed.starts_with("/*") {
            if let Some((_, rest)) = trimmed.split_once("*/") {
                out.push_str(rest);
            } else {
                in_comment = true;
            }
            continue;
        }
        out.push_str(line);
    }
    std::borrow::Cow::Owned(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_simple_script() {
        let content = r#"
*main
[calllua function="scriptMainloop"]
[jump label="next"]
*next
[return]
"#;

        let script = Script::parse("test", content).unwrap();
        assert_eq!(script.labels.get("main"), Some(&0));
        assert_eq!(script.labels.get("next"), Some(&2));
        assert_eq!(script.instructions.len(), 3);
    }

    #[test]
    fn block_comments_are_skipped_without_shifting_lines() {
        // Artemis 允许 `/* … */` 块注释；注释里的标签和文本都不能生效。
        let content = r#"*top
// 行注释
/*
[var name="t.commented" data="1"]
*commented_label
[/if]
*/
[var name="t.kept" data="1"]
"#;
        let script = Script::parse("first.iet", content).unwrap();
        assert_eq!(script.instructions.len(), 1);
        let instruction = &script.instructions[0];
        assert_eq!(instruction.tag, "var");
        assert_eq!(instruction.get("name"), Some("t.kept"));
        // 行号仍指向原始文件的第 8 行
        assert_eq!(instruction.line, 8);
        assert!(script.get_label_line("commented_label").is_none());
        assert!(
            script
                .instructions
                .iter()
                .all(|i| i.tag != "__text" || i.get("text") != Some("/*")),
            "块注释的开头不能被当作剧情文本"
        );
    }

    #[test]
    fn block_comment_stays_inert_inside_lua_blocks() {
        let content = r#"*top
[lua]
function tags.probe(e, p)
  local t = "/* not a comment */"
  e:tag{"var", name="t.lua_text", data=(t)}
end
[/lua]
[calllua function="tags.probe"]
"#;
        let script = Script::parse("lua.iet", content).unwrap();
        let lua = script
            .instructions
            .iter()
            .find(|i| i.tag == "__lua_block")
            .expect("Lua 块必须完整保留");
        let code = lua.get("code").unwrap();
        assert!(code.contains("\"/* not a comment */\""));
    }

    #[test]
    fn block_comment_closing_mid_line_keeps_the_rest() {
        let content = "*top\n/* note */ [var name=\"t.after\" data=\"1\"]\n";
        let script = Script::parse("inline.iet", content).unwrap();
        assert_eq!(script.instructions.len(), 1);
        assert_eq!(script.instructions[0].tag, "var");
        assert_eq!(script.instructions[0].get("name"), Some("t.after"));
    }

    #[test]
    fn test_parse_params() {
        let content = r#"
*test
[uitrans 0="500" time="1000"]
[uitrans fade="$t.trns"]
[jump cond="$t.check==0" label="next"]
"#;

        let script = Script::parse("test", content).unwrap();

        let inst1 = &script.instructions[0];
        assert_eq!(inst1.tag, "uitrans");
        assert_eq!(inst1.get("0"), Some("500"));
        assert_eq!(inst1.get("time"), Some("1000"));

        let inst2 = &script.instructions[1];
        assert_eq!(inst2.get("fade"), Some("$t.trns"));

        let inst3 = &script.instructions[2];
        assert_eq!(inst3.get("cond"), Some("$t.check==0"));
        assert_eq!(inst3.get("label"), Some("next"));
    }

    #[test]
    fn test_parse_unquoted_expression_keeps_internal_spaces() {
        let script = Script::parse(
            "test",
            "[lyevent id=$t.lydialog.id + '.999' type=click mode=enable]",
        )
        .unwrap();
        let instruction = &script.instructions[0];
        assert_eq!(
            instruction.get("id"),
            Some("$t.lydialog.id + '.999'"),
            "未加双引号的表达式不能在空格处被截断"
        );
        assert_eq!(instruction.get("type"), Some("click"));
        assert_eq!(instruction.get("mode"), Some("enable"));
    }

    #[test]
    fn test_parse_text() {
        let content = r#"
*main
这是剧情文本
[return]
"#;

        let script = Script::parse("test", content).unwrap();
        assert_eq!(script.instructions[0].tag, "__text");
        assert_eq!(script.instructions[0].get("text"), Some("这是剧情文本"));
    }

    #[test]
    fn test_get_label_line_empty_label_means_file_start() {
        // jump/call 的 label 缺省语义：空 label 跳到文件开头（行 0）。
        let content = r#"
[stop]
*main
[jump]
"#;
        let script = Script::parse("test", content).unwrap();
        assert_eq!(script.get_label_line(""), Some(0));
        assert_eq!(script.get_label_line("main"), Some(1));
        assert_eq!(script.get_label_line("missing"), None);
    }

    #[test]
    fn test_mixed_text_and_tags_in_one_line() {
        let script = Script::parse("test", "[onlinehead]a@b@[rp]\nplain@\n@\n").unwrap();
        let tags: Vec<&str> = script.instructions.iter().map(|i| i.tag.as_str()).collect();
        assert_eq!(
            tags,
            ["onlinehead", "__text", "@", "rp", "__text", "@", "@"]
        );
        assert_eq!(script.instructions[1].get("text"), Some("a@b"));
        assert_eq!(script.instructions[4].get("text"), Some("plain"));
        assert_eq!(script.instructions[2].line, 1);
        assert_eq!(script.instructions[5].line, 2);
        assert_eq!(script.instructions[6].line, 3);
    }

    #[test]
    fn test_trailing_line_comment_after_tag_is_dropped() {
        // 标签后的 // 行内注释不得变成剧情文本（保持旧解析器行为）
        let script = Script::parse("test", "[rt] // 注释 [rp]").unwrap();
        let tags: Vec<&str> = script.instructions.iter().map(|i| i.tag.as_str()).collect();
        assert_eq!(tags, vec!["rt"]);
    }

    #[test]
    fn wrapped_tag_keeps_bracketed_parameters_and_following_instructions() {
        let source = concat!(
            "[fontdefault\n",
            "    face=\"Example [Book].ttf\"\n",
            "    width=320\n",
            "][fontinit]\n",
            "[caption data=ready]\n",
            "[unmatched text\n",
            "[stop]\n",
        );
        let script = Script::parse("test", source).unwrap();
        let tags: Vec<_> = script
            .instructions
            .iter()
            .map(|i| (i.tag.as_str(), i.line))
            .collect();
        assert_eq!(
            tags,
            [
                ("fontdefault", 1),
                ("fontinit", 4),
                ("caption", 5),
                ("__text", 6),
                ("stop", 7)
            ]
        );
        assert_eq!(
            script.instructions[0].get("face"),
            Some("Example [Book].ttf")
        );
        assert_eq!(script.instructions[0].get("width"), Some("320"));
    }

    #[test]
    fn test_parse_runs_autoinsert_pipeline() {
        // 预处理集成：blankline/linehead/lineend 注入后的指令流
        let content = "[&autoinsert target=\"blankline\" command=\"[onblankline]\"]\n[&autoinsert target=\"linehead\" command=\"[onlinehead]\"]\n[&autoinsert target=\"lineend\" command=\"[onlineend]\"]\n[スライム]\n「ぷるぷる」\n\nおわり";
        let script = Script::parse("test", content).unwrap();
        let tags: Vec<&str> = script.instructions.iter().map(|i| i.tag.as_str()).collect();
        assert_eq!(
            tags,
            vec![
                "スライム",
                "onlinehead",
                "__text",
                "onlineend",
                "onblankline",
                "onlinehead",
                "__text",
                "onlineend",
            ]
        );
        // 预处理一行进一行出：行号仍指向原始脚本
        assert_eq!(script.instructions[0].line, 4); // [スライム]
        assert_eq!(script.instructions[1].line, 5); // 「ぷるぷる」行
        assert_eq!(script.instructions[4].line, 6); // 空行展开
        assert_eq!(script.instructions[5].line, 7); // おわり行
    }

    #[test]
    fn test_parse_runs_scpsupport_pipeline() {
        // docs/tag/preprocessor/scpsupport.md 第二例
        let content = "[&scpsupport mode=\"init\"]\n[&scpsupport mode=\"add\" command=\"@\"]\n[&scpsupport mode=\"add\" command=\"rp\"]\n[&scpsupport mode=\"add\" char=\"】\" command=\"rt\"]\n【スライム】\n「ぷるぷる」";
        let script = Script::parse("test", content).unwrap();
        let tags: Vec<&str> = script.instructions.iter().map(|i| i.tag.as_str()).collect();
        assert_eq!(tags, vec!["__text", "rt", "__text", "@", "rp"]);
        assert_eq!(script.instructions[0].get("text"), Some("【スライム】"));
        assert_eq!(script.instructions[2].get("text"), Some("「ぷるぷる」"));
    }

    #[test]
    fn test_parse_with_tag_ini_linetag() {
        let ini = preprocess::TagIni::from_pairs([("chara", vec!["file", "x", "y"])]);
        let content = "[&linetag allow=\"1\"]\nchara aya01,100,200\n「テキスト」";
        let script = Script::parse_with_tag_ini("test", content, Some(&ini)).unwrap();
        let inst = &script.instructions[0];
        assert_eq!(inst.tag, "chara");
        assert_eq!(inst.get("file"), Some("aya01"));
        assert_eq!(inst.get("x"), Some("100"));
        assert_eq!(inst.get("y"), Some("200"));
        assert_eq!(script.instructions[1].tag, "__text");
    }

    #[test]
    fn test_parse_uses_globally_installed_tag_ini() {
        // 全局注册路径：install_tag_ini 后 Script::parse 自动引用。
        // 注意：其它测试不依赖全局表（都用显式 API），并行下安全。
        let ini = preprocess::TagIni::from_pairs([("gtagx", vec!["p1", "p2"])]);
        preprocess::install_tag_ini(Some(ini));
        let content = "[&linetag allow=\"1\"]\ngtagx v1,v2";
        let script = Script::parse("test", content).unwrap();
        preprocess::install_tag_ini(None);

        let inst = &script.instructions[0];
        assert_eq!(inst.tag, "gtagx");
        assert_eq!(inst.get("p1"), Some("v1"));
        assert_eq!(inst.get("p2"), Some("v2"));
    }

    #[test]
    fn test_lua_block_still_parses_with_preprocessor_present() {
        // 预处理器不得改写 lua 块内部（含空行），也不影响块收集
        let content = "[&autoinsert target=\"blankline\" command=\"[rp]\"]\n[lua]\nlocal a = 1\n\nreturn a\n[/lua]\n[stop]";
        let script = Script::parse("test", content).unwrap();
        assert_eq!(script.instructions[0].tag, "__lua_block");
        assert_eq!(
            script.instructions[0].get("code"),
            Some("local a = 1\n\nreturn a")
        );
        assert_eq!(script.instructions[1].tag, "stop");
    }

    #[test]
    fn test_instruction_methods() {
        let inst = Instruction {
            tag: "test".to_string(),
            params: {
                let mut m = HashMap::new();
                m.insert("key1".to_string(), "value1".to_string());
                m.insert("0".to_string(), "default".to_string());
                m
            },
            line: 1,
        };

        assert_eq!(inst.get("key1"), Some("value1"));
        assert_eq!(inst.get("key2"), None);
        assert_eq!(inst.get_or("key2", "fallback"), "fallback");
        assert_eq!(inst.get_default(), Some("default"));
        assert!(inst.has("key1"));
        assert!(!inst.has("key2"));
    }
}
