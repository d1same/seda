//! Pure text helpers for dictation and meetings: snippets, the box already on screen,
//! and the people on a calendar appointment. No Windows calls, so these can be tested alone.

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Appointment {
    pub subject: String,
    /// Other people on the call, already filtered. Full names, not the user.
    pub people: Vec<String>,
}

/// "my email" and the phrases saved in Settings, longest first.
pub fn expand_snippets(text: &str, snippets: &[(&str, &str)]) -> String {
    let mut items: Vec<(&str, &str)> = snippets
        .iter()
        .copied()
        .filter(|(say, paste)| !say.trim().is_empty() && !paste.is_empty())
        .collect();
    items.sort_by_key(|(say, _)| std::cmp::Reverse(say.chars().count()));
    let mut out = text.to_string();
    for (say, paste) in items {
        out = replace_phrase(&out, say.trim(), paste);
    }
    out
}

/// Spoken shortcuts that come from the email address in Settings.
pub fn email_phrases(email: &str) -> Vec<(&'static str, String)> {
    let email = email.trim();
    if email.is_empty() {
        return Vec::new();
    }
    vec![("my email", email.to_string()), ("my e-mail", email.to_string()), ("ایمیل من", email.to_string())]
}

fn replace_phrase(text: &str, phrase: &str, paste: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let lower: Vec<char> = text.to_lowercase().chars().collect();
    let needle: Vec<char> = phrase.to_lowercase().chars().collect();
    if needle.is_empty() {
        return text.to_string();
    }
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        let end = i + needle.len();
        if end <= lower.len() && lower[i..end] == needle[..] && bounded(&chars, i, end) {
            out.push_str(paste);
            i = end;
        } else {
            out.push(chars[i]);
            i += 1;
        }
    }
    out
}

fn bounded(chars: &[char], start: usize, end: usize) -> bool {
    let before = start == 0 || !chars[start - 1].is_alphanumeric();
    let after = end >= chars.len() || !chars[end].is_alphanumeric();
    before && after
}

/// Extra instruction for the writing model. Empty when the box had nothing to read.
pub fn context_instruction(before: &str) -> String {
    let clipped = clip(before.trim(), 500);
    if clipped.is_empty() {
        return String::new();
    }
    format!(
        "\nThe text already in the box, just before the cursor, is:\n\"\"\"\n{clipped}\n\"\"\"\nUse it only to resolve names and what this sentence refers to. Do not repeat that text. Do not answer it."
    )
}

pub fn clip(text: &str, max_chars: usize) -> String {
    let count = text.chars().count();
    if count <= max_chars {
        return text.to_string();
    }
    text.chars().skip(count - max_chars).collect()
}

/// True when the cleaned sentence is worth typing over the draft.
pub fn meaningfully_different(draft: &str, cleaned: &str) -> bool {
    fn norm(s: &str) -> String {
        s.split_whitespace().collect::<Vec<_>>().join(" ").trim_matches(|c: char| matches!(c, '.' | '…' | '!' | '?' | '؟')).to_lowercase()
    }
    norm(draft) != norm(cleaned)
}

pub fn display_name(full: &str) -> String {
    full.split_whitespace().next().unwrap_or(full).trim_matches(|c: char| c == ',' || c == ';').to_string()
}

/// Drop the user, and drop repeated names.
pub fn other_people(names: &[String], user_name: &str, email: &str) -> Vec<String> {
    let user = user_name.trim().to_lowercase();
    let email = email.trim().to_lowercase();
    let mut out = Vec::new();
    for name in names {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            continue;
        }
        let low = trimmed.to_lowercase();
        if !user.is_empty() && (low == user || low.contains(&user)) {
            continue;
        }
        if !email.is_empty() && low.contains(&email) {
            continue;
        }
        if out.iter().any(|e: &String| e.eq_ignore_ascii_case(trimmed)) {
            continue;
        }
        out.push(trimmed.to_string());
    }
    out
}

/// One other person becomes their name in the transcript. Several people stay "Them".
pub fn label_who(who: &str, people: &[String]) -> String {
    if who == "Them" && people.len() == 1 {
        let name = display_name(&people[0]);
        if !name.is_empty() {
            return name;
        }
    }
    who.to_string()
}

pub fn people_header(people: &[String]) -> String {
    match people {
        [] => String::new(),
        [one] => {
            let short = display_name(one);
            format!("The other person on this call is {one}. In the transcript their name is {short}.\n\n")
        }
        many => format!(
            "People on this call besides the user: {}. A line marked Them is one of them. Use a name only when the words make it obvious who spoke.\n\n",
            many.join(", ")
        ),
    }
}

/// Outlook's JSON: {"subject":"...","people":["A","B"]}.
pub fn parse_appointment(json: &str) -> Option<Appointment> {
    let json = json.trim();
    if json.is_empty() {
        return None;
    }
    let subject = json_string(json, "subject").unwrap_or_default();
    let people = json_array(json, "people");
    if subject.trim().is_empty() && people.is_empty() {
        return None;
    }
    Some(Appointment { subject: subject.trim().to_string(), people })
}

fn json_string(json: &str, key: &str) -> Option<String> {
    let pattern = format!("\"{key}\"");
    let at = json.find(&pattern)?;
    let rest = json[at + pattern.len()..].trim_start();
    let rest = rest.strip_prefix(':')?.trim_start();
    let rest = rest.strip_prefix('"')?;
    Some(unescape(rest))
}

fn json_array(json: &str, key: &str) -> Vec<String> {
    let pattern = format!("\"{key}\"");
    let Some(at) = json.find(&pattern) else { return Vec::new() };
    let rest = json[at + pattern.len()..].trim_start();
    let Some(rest) = rest.strip_prefix(':').map(str::trim_start) else { return Vec::new() };
    // PowerShell collapses a one-person list into a string: "people":"Bob".
    if !rest.starts_with('[') {
        let Some(body) = rest.strip_prefix('"') else { return Vec::new() };
        let value = unescape(body);
        return if value.is_empty() { Vec::new() } else { vec![value] };
    }
    let Some(rest) = rest.strip_prefix('[').map(str::trim_start) else { return Vec::new() };
    let mut out = Vec::new();
    let mut left = rest;
    while let Some(start) = left.find('"') {
        let body = &left[start + 1..];
        let value = unescape(body);
        let used = scan_string_len(body).max(1);
        if !value.is_empty() {
            out.push(value);
        }
        left = body.get(used..).unwrap_or("");
        if left.trim_start().starts_with(']') {
            break;
        }
    }
    out
}

/// Bytes consumed inside a JSON string body, not counting the opening quote. Stops at the closing quote.
fn scan_string_len(body: &str) -> usize {
    let mut escaped = false;
    for (i, c) in body.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if c == '\\' {
            escaped = true;
            continue;
        }
        if c == '"' {
            return i + c.len_utf8();
        }
    }
    body.len()
}

fn unescape(body: &str) -> String {
    let mut out = String::new();
    let mut chars = body.chars();
    while let Some(c) = chars.next() {
        if c == '"' {
            break;
        }
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('u') => {
                let hex: String = chars.by_ref().take(4).collect();
                if let Some(ch) = u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32) {
                    out.push(ch);
                }
            }
            Some(other) => out.push(other),
            None => {}
        }
    }
    out
}

/// Parsed spoken translation command (e.g. "Translate to Greek: good morning").
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TranslateCmd {
    pub lang_code: &'static str,
    pub lang_name: &'static str,
    pub short_name: &'static str,
    pub body: String,
}

const TRANSLATE_LANGS: &[(&str, &str, &str, &[&str])] = &[
    ("en", "English", "English", &["english", "αγγλικά", "αγγλικα", "انگلیسی", "inglés", "ingles", "英文", "英语"]),
    ("el", "Greek", "Greek", &["greek", "ελληνικά", "ελληνικα", "یونانی", "griego", "希腊语", "希腊文"]),
    ("zh", "Chinese (Simplified)", "Chinese", &["simplified chinese", "traditional chinese", "mandarin chinese", "chinese", "mandarin", "中文", "汉语", "普通话", "چینی", "chino", "κινεζικά", "κινεζικα"]),
    ("fa", "Persian (Farsi)", "Persian", &["persian", "farsi", "فارسی", "پارسی", "persa", "περσικά", "περσικα", "波斯语"]),
    ("es", "Spanish", "Spanish", &["spanish", "español", "espanol", "اسپانیایی", "ισπανικά", "ισπανικα", "西班牙语"]),
    ("fr", "French", "French", &["french", "français", "francais", "فرانسوی", "فرانسه", "francés", "frances", "γαλλικά", "γαλλικα", "法语"]),
    ("de", "German", "German", &["german", "deutsch", "آلمانی", "alemán", "aleman", "γερμανικά", "γερμανικα", "德语"]),
    ("ar", "Arabic", "Arabic", &["arabic", "عربی", "العربية", "árabe", "arabe", "αραβικά", "αραβικα", "阿拉伯语"]),
    ("ja", "Japanese", "Japanese", &["japanese", "日本語", "ژاپنی", "japonés", "japones", "ιαπωνικά", "ιαπωνικα", "日语", "日文"]),
    ("ko", "Korean", "Korean", &["korean", "한국어", "کره‌ای", "کره ای", "coreano", "κορεάτικα", "κορεατικα", "韩语"]),
    ("hi", "Hindi", "Hindi", &["hindi", "हिन्दी", "هندی", "ίνδικα", "印地语"]),
    ("pt", "Portuguese", "Portuguese", &["portuguese", "português", "portugues", "پرتغالی", "πορτογαλικά", "πορτογαλικα", "葡萄牙语"]),
    ("it", "Italian", "Italian", &["italian", "italiano", "ایتالیایی", "ιταλικά", "ιταλικα", "意大利语"]),
    ("ru", "Russian", "Russian", &["russian", "русский", "روسی", "ruso", "ρωσικά", "ρωσικα", "俄语"]),
    ("tr", "Turkish", "Turkish", &["turkish", "türkçe", "turkce", "ترکی", "turco", "τουρκικά", "τουρκικα", "土耳其语"]),
    ("nl", "Dutch", "Dutch", &["dutch", "nederlands", "هلندی", "holandés", "neerlandés", "ολλανδικά", "ολλανδικα", "荷兰语"]),
    ("pl", "Polish", "Polish", &["polish", "polski", "لهستانی", "polaco", "πολωνικά", "πολωνικα", "波兰语"]),
    ("uk", "Ukrainian", "Ukrainian", &["ukrainian", "українська", "اوکراینی", "ucraniano", "ουκρανικά", "ουκρανικα", "乌克兰语"]),
    ("ur", "Urdu", "Urdu", &["urdu", "اردو", "ουρντού", "乌尔都语"]),
    ("he", "Hebrew", "Hebrew", &["hebrew", "עברית", "عبری", "hebreo", "εβραϊκά", "εβραικα", "希伯来语"]),
    ("vi", "Vietnamese", "Vietnamese", &["vietnamese", "tiếng việt", "ویتنامی", "vietnamita", "βιετναμέζικα", "越南语"]),
    ("id", "Indonesian", "Indonesian", &["indonesian", "bahasa indonesia", "اندونزیایی", "indonesio", "ινδονησιακά", "印尼语"]),
];

fn strip_ci_prefix<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    let mut sc = s.char_indices();
    for pc in prefix.chars() {
        let (_, ch) = sc.next()?;
        if ch.to_lowercase().next() != pc.to_lowercase().next() {
            return None;
        }
    }
    let rest = match sc.next() {
        Some((idx, _)) => &s[idx..],
        None => "",
    };
    Some(rest)
}

fn is_sep_or_end(s: &str, cjk_alias: bool) -> bool {
    match s.chars().next() {
        None => true,
        Some(c) if cjk_alias => !c.is_ascii_alphanumeric(),
        Some(c) => !c.is_alphanumeric() && c != '\u{200c}',
    }
}

fn trim_command_sep(s: &str) -> &str {
    s.trim_start_matches(|c: char| {
        c.is_whitespace() || matches!(c, ',' | '،' | '，' | ':' | '：' | ';' | '.' | '。' | '-' | '–' | '—' | '"' | '\'' | '“' | '”')
    })
    .trim()
}

fn match_lang_prefix(s: &str) -> Option<(&'static str, &'static str, &'static str, &str)> {
    let s = s.trim_start();
    let mut best: Option<(&'static str, &'static str, &'static str, usize, &str)> = None;
    for &(code, full, short, aliases) in TRANSLATE_LANGS {
        for &alias in aliases {
            if let Some(rest) = strip_ci_prefix(s, alias) {
                let cjk_alias = alias.chars().any(|c| matches!(c, '\u{3040}'..='\u{9FFF}'));
                if is_sep_or_end(rest, cjk_alias) {
                    let len = alias.chars().count();
                    if best.is_none_or(|b| len > b.3) {
                        best = Some((code, full, short, len, rest));
                    }
                }
            }
        }
    }
    best.map(|(code, full, short, _, rest)| (code, full, short, rest))
}

/// Detect an explicit leading spoken translation command such as:
/// - "Translate to Greek, good morning" / "Translate this to Spanish: ..." / "Translate into Chinese, ..."
/// - Native equivalents: "Μετάφρασε στα αγγλικά: ...", "ترجمه به انگلیسی: ...", "به انگلیسی ترجمه کن ...",
///   "Traduce al inglés: ...", "翻译成英文：..."
/// Returns `None` for normal sentences mentioning translation (e.g. "Can you translate this document?")
/// or commands with no sentence body after the language name.
pub fn parse_translate_command(text: &str) -> Option<TranslateCmd> {
    let trimmed = text.trim().trim_start_matches(|c: char| matches!(c, '"' | '\'' | '“' | '«'));

    // Standard "<prefix> <language> [sep] <body>" forms
    const PREFIXES: &[&str] = &[
        "please translate this into ",
        "please translate this to ",
        "please translate this in ",
        "please translate it into ",
        "please translate it to ",
        "please translate it in ",
        "please translate into ",
        "please translate to ",
        "please translate in ",
        "translate this into ",
        "translate this to ",
        "translate this in ",
        "translate it into ",
        "translate it to ",
        "translate it in ",
        "translate into ",
        "translate to ",
        "translate in ",
        "μετάφρασέ το στα ",
        "μεταφρασε το στα ",
        "μετάφρασε στα ",
        "μεταφρασε στα ",
        "μετάφραση στα ",
        "μεταφραση στα ",
        "ترجمه کن به ",
        "ترجمه به ",
        "tradúcelo al ",
        "traducelo al ",
        "traduce esto al ",
        "traduce al ",
        "traduce a ",
        "请翻译成",
        "帮我翻译成",
        "翻译成",
    ];
    for &pfx in PREFIXES {
        if let Some(after_pfx) = strip_ci_prefix(trimmed, pfx) {
            if let Some((code, full, short, after_lang)) = match_lang_prefix(after_pfx) {
                let body = trim_command_sep(after_lang);
                if body.chars().any(char::is_alphanumeric) {
                    return Some(TranslateCmd { lang_code: code, lang_name: full, short_name: short, body: body.to_string() });
                }
            }
            return None;
        }
    }

    // Persian SOV order: "به <language> ترجمه کن <body>"
    if let Some(after_be) = strip_ci_prefix(trimmed, "به ") {
        if let Some((code, full, short, after_lang)) = match_lang_prefix(after_be) {
            let rest = after_lang.trim_start();
            for verb in ["ترجمه کن", "ترجمه کنید"] {
                if let Some(after_verb) = strip_ci_prefix(rest, verb) {
                    if is_sep_or_end(after_verb, false) {
                        let body = trim_command_sep(after_verb);
                        if body.chars().any(char::is_alphanumeric) {
                            return Some(TranslateCmd { lang_code: code, lang_name: full, short_name: short, body: body.to_string() });
                        }
                    }
                }
            }
        }
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expands_my_email_and_leaves_the_word_inside_another_word() {
        let email = "moe@example.com";
        let phrases = email_phrases(email);
        let refs: Vec<(&str, &str)> = phrases.iter().map(|(k, v)| (*k, v.as_str())).collect();
        let got = expand_snippets("send it to my email today", &refs);
        assert_eq!(got, "send it to moe@example.com today");
        assert_eq!(expand_snippets("myemail stays", &refs), "myemail stays");
    }

    #[test]
    fn longer_snippet_wins() {
        let got = expand_snippets("say my email address please", &[("my email address", "ADDR"), ("my email", "SHORT")]);
        assert_eq!(got, "say ADDR please");
    }

    #[test]
    fn context_is_the_end_of_a_long_box() {
        let long = "a".repeat(800);
        let hint = context_instruction(&long);
        assert!(hint.contains(&"a".repeat(500)));
        assert!(!hint.contains(&"a".repeat(501)));
        assert!(context_instruction("  ").is_empty());
    }

    #[test]
    fn a_period_alone_is_not_a_new_sentence() {
        assert!(!meaningfully_different("send the report", "Send the report."));
        assert!(meaningfully_different("send the report", "Send the report to Sam."));
    }

    #[test]
    fn drops_the_user_and_names_the_other_person() {
        let people = other_people(&["Moe Mobasheri".into(), "Bob Driscoll".into(), "Bob Driscoll".into()], "Moe", "");
        assert_eq!(people, vec!["Bob Driscoll".to_string()]);
        assert_eq!(label_who("Them", &people), "Bob");
        assert_eq!(label_who("You", &people), "You");
        assert!(people_header(&people).contains("Bob Driscoll"));
    }

    #[test]
    fn parses_outlook_json() {
        let appt = parse_appointment(r#"{"subject":"Calendar sync","people":["Bob Driscoll","Moe"]}"#).unwrap();
        assert_eq!(appt.subject, "Calendar sync");
        assert_eq!(appt.people, vec!["Bob Driscoll".to_string(), "Moe".to_string()]);
        let one = parse_appointment(r#"{"subject":"Caf\u00e9 sync","people":"Bob Driscoll"}"#).unwrap();
        assert_eq!(one.subject, "Café sync");
        assert_eq!(one.people, vec!["Bob Driscoll".to_string()]);
    }

    #[test]
    fn parses_leading_translate_commands_and_ignores_normal_sentences() {
        let el = parse_translate_command("Translate to Greek, good morning, let's meet at 11.").unwrap();
        assert_eq!(el.lang_code, "el");
        assert_eq!(el.short_name, "Greek");
        assert_eq!(el.body, "good morning, let's meet at 11.");

        let es = parse_translate_command("Translate this to Spanish: Please send the invoice.").unwrap();
        assert_eq!(es.lang_code, "es");
        assert_eq!(es.body, "Please send the invoice.");

        let zh = parse_translate_command("Translate into Mandarin. We ship tomorrow.").unwrap();
        assert_eq!(zh.lang_code, "zh");
        assert_eq!(zh.body, "We ship tomorrow.");

        let fa = parse_translate_command("Translate to Farsi: Hello, how are you?").unwrap();
        assert_eq!(fa.lang_code, "fa");
        assert_eq!(fa.body, "Hello, how are you?");

        let en_from_fa = parse_translate_command("به انگلیسی ترجمه کن: سلام فردا جلسه داریم").unwrap();
        assert_eq!(en_from_fa.lang_code, "en");
        assert_eq!(en_from_fa.body, "سلام فردا جلسه داریم");

        let en_from_el = parse_translate_command("Μετάφρασε στα αγγλικά, αύριο έχουμε συνάντηση").unwrap();
        assert_eq!(en_from_el.lang_code, "en");
        assert_eq!(en_from_el.body, "αύριο έχουμε συνάντηση");

        let en_from_es = parse_translate_command("Traduce al inglés: Hola, enviamos la factura mañana").unwrap();
        assert_eq!(en_from_es.lang_code, "en");
        assert_eq!(en_from_es.body, "Hola, enviamos la factura mañana");

        let en_from_zh = parse_translate_command("翻译成英文：我们明天上午十点开会").unwrap();
        assert_eq!(en_from_zh.lang_code, "en");
        assert_eq!(en_from_zh.body, "我们明天上午十点开会");

        let zh_in = parse_translate_command("Translate in Chinese, please review the budget.").unwrap();
        assert_eq!(zh_in.lang_code, "zh");
        assert_eq!(zh_in.body, "please review the budget.");

        let el_pls = parse_translate_command("Please translate to Greek, see you at five.").unwrap();
        assert_eq!(el_pls.lang_code, "el");
        assert_eq!(el_pls.body, "see you at five.");

        // Must NEVER hijack normal sentences, mid-sentence mentions, or empty bodies.
        assert!(parse_translate_command("Can you translate this to Spanish?").is_none());
        assert!(parse_translate_command("This, then that. By the way, translate this to Spanish.").is_none());
        assert!(parse_translate_command("In the meeting we should translate to Chinese later.").is_none());
        assert!(parse_translate_command("Translate this document to Greek please.").is_none());
        assert!(parse_translate_command("Please translate this document to Chinese.").is_none());
        assert!(parse_translate_command("Translate to Spanish.").is_none());
        assert!(parse_translate_command("Translate to Klingon, hello world").is_none());
    }
}
