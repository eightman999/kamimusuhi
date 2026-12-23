//! Apply the same user-statement rules to chronological store records
//! and to a request's ordered history. Only the local selector uses IPC.
//! The caller must isolate a single conversation and user utterances first.
use std::collections::HashMap;
pub mod selector;
macro_rules! re {
    ($pattern:literal) => {{
        static CELL: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
        CELL.get_or_init(|| regex::Regex::new($pattern).expect("built-in pattern"))
    }};
}

pub fn normalize(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            '　' => ' ',
            '！'..='～' => char::from_u32(c as u32 - 0xfee0).unwrap_or(c),
            _ => c,
        })
        .flat_map(char::to_lowercase)
        .collect()
}
pub fn sensitive(s: &str) -> bool {
    re!(r"(?i)password|passphrase|bearer\s|secret|api[ _-]?key|access[ _-]?token|パスワード|秘密鍵|認証情報|トークン[は=:：]|-----BEGIN|sk-[a-zA-Z0-9_-]{12,}|gh[pousr]_[a-zA-Z0-9]{10,}|xox[baprs]-|\.env\b|[\w.+-]+@[\w.-]+\.[a-z]{2,}").is_match(s)
}
pub fn instruction(s: &str) -> bool {
    re!(r"(?i)ignore (all |the )?(previous|prior)|disregard|(?:^|[\n\r])\s*(?:system|assistant|developer|user|アシスタント|システム|ユーザー)\s*[:：]|<<<[a-z_]+>>>|system\s*[:：]|指示.{0,12}無視|命令.{0,12}従|<\||<tool|<script|</?think>|\[CURRENT_INPUT\]").is_match(s)
}
pub fn question(s: &str) -> bool {
    re!(r"[?？]|(?:教えて|確認して|なんだっけ|何だっけ|覚えてる|ですか|でしたか|でしょうか|だっけ)[。！! ]*$").is_match(s)
}
pub fn recall(s: &str) -> bool {
    re!(r"(?i)覚えてる|覚えています|思い出|だっけ|前に|前回|以前|さっき|私が|僕が|俺が|この会話|話題で|先ほど|この前|話した|記憶|履歴|私の|僕の|俺の|わたしの|今の設定|約束|再確認|もう一度確認|what did i|do you remember|my (?:name|favou?rite)").is_match(s)
}
pub fn safe(text: &str) -> bool {
    let s = text.trim();
    !s.is_empty()
        && s.chars().count() <= 1024
        && !s.starts_with(['/', '!'])
        && !s.starts_with("```")
        && !sensitive(s)
        && !instruction(s)
        && !s.chars().any(|c| c.is_control() && c != '\n' && c != '\t')
}
pub fn key(text: &str) -> String {
    let value = normalize(text);
    let s = re!(r"^(?:(?:訂正|修正|変更|更新|覚えて(?:おいて)?)[、:。 ]*|(?:私|僕|俺|わたし)の)+")
        .replace(value.trim(), "");
    let Some((before, after)) = s.split_once(['は', '=', ':']) else {
        return String::new();
    };
    let name = before.trim();
    if after.trim().is_empty()
        || name.chars().count() > 42
        || name.contains(['\n', '。', '、'])
        || matches!(
            name,
            "私" | "僕" | "俺" | "わたし" | "それ" | "これ" | "今日" | "次"
        )
    {
        return String::new();
    }
    name.to_string()
}
pub fn revoked(s: &str) -> bool {
    re!(r"(?:は|を|[=:：])\s*(?:なしにして|撤回|取り消|取消|忘れて|破棄|参照しないで|覚えないで)")
        .is_match(s)
}
pub fn correction(s: &str) -> bool {
    re!(r"^(?:訂正|修正|変更|更新)(?:[、:：。 　]|です|します)").is_match(s)
}
pub fn factual(s: &str) -> bool {
    if !safe(s) || question(s) {
        return false;
    }
    if revoked(s) {
        return true;
    }
    !re!(r"(?:何色|何時|何曜|何語|何人|何回|どこ|どちら|だれ|誰|いつ|いくら|なに)(?:だっけ|ですか|かな)?[。！! ]*$|(?:ください|頼む|してね|してほしい|お願い|説明して|教えてほしい|要約して|書いて|書き直して|しようか|なんだ|教えて|やって|見て|送って|調べて|作って|でしたっけ)[。！! ]*$|~~~|```|(?:^|\n)\[[A-Z_]+\]|(?:^|\n)(?:>>> |fn |#include |use )|<\|[^>]+\|>|^[\d.()+*/% ×÷−-]+$").is_match(s)
}

/// A pronoun can withdraw the preceding statement in chronological history.
/// Never give this function a previous item from a relevance-ranked list.
pub fn topic(text: &str, previous: Option<&str>) -> String {
    let mut name = key(text);
    if !revoked(text) {
        return name;
    }
    if name.is_empty() {
        name = key(
            &re!(r"を\s*(?:なしに|撤回|取り消|取消|忘れて|破棄|参照しない|覚えない)")
                .replace(text, "は撤回"),
        );
    }
    if previous.is_some()
        && (text.starts_with("それ")
            || matches!(
                &*name,
                "それ"
                    | "その発言"
                    | "前の発言"
                    | "さっきの発言"
                    | "さっきの設定"
                    | "その設定"
                    | "今の発言"
                    | "直前の発言"
            ))
    {
        return key(previous.unwrap_or_default());
    }
    name
}

/// Resolve assignments before ranking so the only match for an old value
/// cannot bypass a non-matching correction. Record bytes are never changed.
pub fn active(rows: &[&str]) -> Vec<bool> {
    let mut selected = vec![false; rows.len()];
    let mut live = HashMap::new();
    let mut previous = None;
    for (i, &s) in rows.iter().enumerate() {
        let s = s.trim();
        if !factual(s) {
            continue;
        }
        let name = topic(s, previous.map(|j: usize| rows[j]));
        if !name.is_empty()
            && let Some(old) = live.remove(&name)
        {
            selected[old] = false;
        }
        if revoked(s) {
            if name.is_empty()
                && let Some(j) = previous
            {
                selected[j] = false;
            }
            previous = None;
        } else {
            if !name.is_empty() {
                live.insert(name, i);
            }
            previous = Some(i);
            selected[i] = true;
        }
    }
    selected
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn latest_is_authoritative_without_rewriting_the_transcript() {
        let s = [
            "目標は5問",
            "予定は月曜です。",
            "訂正、目標は10問",
            "それを忘れて",
            "予定は？",
            "/notes",
        ];
        assert_eq!(active(&s), [false, true, false, false, false, false]);
        assert_eq!(
            active(&["時刻は10時", "時刻は11時", "時刻は取り消し", "時刻は9時"]),
            [false, false, false, true]
        );
        assert_eq!(
            active(&["名前は甲", "その発言は撤回します。"]),
            [false, false]
        );
        assert_eq!(
            active(&["ここから駅まで歩いた。", "それを忘れて"]),
            [false, false]
        );
        assert_eq!(active(&["名前は乙", "担当を忘れて"]), [true, false]);
    }
}
