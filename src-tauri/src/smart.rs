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
    // Map each lowercased char back to its original char index so multi-char lowercase expansions
    // (such as Turkish 'İ' -> 'i' + '\u{0307}') never desync slice offsets.
    let mut lower: Vec<char> = Vec::with_capacity(chars.len());
    let mut lower_to_orig: Vec<usize> = Vec::with_capacity(chars.len());
    let mut orig_to_lower: Vec<usize> = Vec::with_capacity(chars.len() + 1);
    for (idx, &c) in chars.iter().enumerate() {
        orig_to_lower.push(lower.len());
        for lc in c.to_lowercase() {
            lower.push(lc);
            lower_to_orig.push(idx);
        }
    }
    orig_to_lower.push(lower.len());
    let needle: Vec<char> = phrase.to_lowercase().chars().collect();
    if needle.is_empty() {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < chars.len() {
        let li = orig_to_lower[i];
        let lend = li + needle.len();
        if lend <= lower.len() && lower[li..lend] == needle[..] {
            // Ensure match ends on a full original character boundary.
            let orig_end = if lend == lower.len() {
                chars.len()
            } else {
                let next_orig = lower_to_orig[lend];
                if orig_to_lower[next_orig] == lend { next_orig } else { usize::MAX }
            };
            if orig_end != usize::MAX && bounded(&chars, i, orig_end) {
                out.push_str(paste);
                i = orig_end;
                continue;
            }
        }
        out.push(chars[i]);
        i += 1;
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
    let user_words: Vec<&str> = user.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect();
    let email = email.trim().to_lowercase();
    let mut out = Vec::new();
    for name in names {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            continue;
        }
        let low = trimmed.to_lowercase();
        let name_words: Vec<&str> = low.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect();
        let is_user = !user.is_empty()
            && (low == user || (!user_words.is_empty() && user_words.iter().all(|uw| name_words.contains(uw))));
        if is_user {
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

#[cfg(test)]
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

fn sanitize_meta(s: &str, max_chars: usize) -> String {
    let cleaned: String = s
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    cleaned.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(max_chars).collect()
}

/// Outlook's JSON: {"subject":"...","people":["A","B"]} (PowerShell collapses a 1-item list into a string).
pub fn parse_appointment(json: &str) -> Option<Appointment> {
    let json = json.trim().trim_start_matches('\u{feff}');
    if json.is_empty() {
        return None;
    }
    let val: serde_json::Value = serde_json::from_str(json).ok()?;
    let subject = val.get("subject").and_then(|v| v.as_str()).map(|s| sanitize_meta(s, 160)).unwrap_or_default();
    let people: Vec<String> = match val.get("people") {
        Some(serde_json::Value::Array(arr)) => arr
            .iter()
            .filter_map(|v| v.as_str())
            .map(|s| sanitize_meta(s, 80))
            .filter(|s| !s.is_empty())
            .take(40)
            .collect(),
        Some(serde_json::Value::String(s)) => {
            let clean = sanitize_meta(s, 80);
            if clean.is_empty() { Vec::new() } else { vec![clean] }
        }
        _ => Vec::new(),
    };
    if subject.is_empty() && people.is_empty() {
        return None;
    }
    Some(Appointment { subject, people })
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
    ("zh-TW", "Chinese (Traditional)", "Traditional Chinese", &["traditional chinese", "繁體中文", "繁体中文"]),
    ("zh", "Chinese (Simplified)", "Chinese", &["simplified chinese", "mandarin chinese", "chinese", "mandarin", "中文", "汉语", "普通话", "چینی", "chino", "κινεζικά", "κινεζικα"]),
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

/// A speaker name discovered from live conversation speech.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpokenName {
    pub name: String,
    /// True when the remote speaker introduced themselves ("Hi, this is Nikos"); false when "You"
    /// addressed them ("Hey Nikos, how are you?").
    pub self_intro: bool,
}

const NAME_STOPWORDS: &[&str] = &[
    // Pronouns, greetings, fillers, common English words after "I'm / it's / hi / hey / thanks"
    "a", "an", "the", "i", "me", "my", "mine", "you", "your", "yours", "we", "us", "our", "they", "them", "their",
    "he", "him", "his", "she", "her", "hers", "it", "its", "this", "that", "these", "those", "here", "there",
    "hi", "hey", "hello", "bye", "goodbye", "welcome", "please", "thanks", "thank", "sorry", "excuse",
    "yes", "yeah", "yep", "yup", "no", "nope", "nah", "ok", "okay", "sure", "fine", "good", "great", "well",
    "nice", "cool", "awesome", "perfect", "right", "wrong", "true", "false", "maybe", "probably", "actually",
    "basically", "honestly", "seriously", "really", "very", "pretty", "quite", "just", "only", "still", "already",
    "almost", "always", "never", "often", "sometimes", "today", "tomorrow", "yesterday", "tonight", "now", "then",
    "later", "soon", "again", "back", "away", "out", "in", "on", "off", "up", "down", "over", "under", "about",
    "into", "from", "with", "without", "for", "to", "at", "by", "of", "as", "if", "so", "but", "and", "or", "not",
    "all", "both", "each", "every", "some", "any", "most", "much", "many", "more", "less", "few", "lot", "lots",
    "everyone", "everybody", "someone", "somebody", "anyone", "anybody", "nobody", "nothing", "everything", "something",
    "guys", "folks", "team", "people", "friends", "friend", "buddy", "bro", "mate", "man", "men", "woman", "sir",
    "kid", "kids", "guy", "girl", "dude", "pal", "son", "honey", "dear", "folks",
    "madam", "ma'am", "boss", "chief", "doctor", "prof", "professor", "mr", "mrs", "ms", "miss", "dr",
    "admin", "support", "helpdesk", "sales", "billing", "service", "front", "desk", "client", "customer", "user",
    "caller", "manager", "owner", "company", "server", "system", "computer", "laptop", "email", "account", "login",
    "microsoft", "google", "outlook", "excel", "teams", "zoom", "mon", "tue", "wed", "thu", "fri", "sat", "sun",
    "calling", "speaking", "talking", "listening", "working", "waiting", "looking", "trying", "going", "coming",
    "doing", "having", "getting", "making", "taking", "giving", "saying", "telling", "asking", "thinking", "feeling",
    "seeing", "hearing", "watching", "reading", "writing", "sending", "sharing", "showing", "checking", "testing",
    "running", "starting", "stopping", "finishing", "leaving", "staying", "sitting", "standing", "driving", "walking",
    "eating", "drinking", "sleeping", "moving", "helping", "hoping", "wondering", "guessing", "assuming", "expecting",
    "ready", "busy", "free", "late", "early", "done", "finished", "tired", "sick", "happy", "glad", "excited",
    "worried", "afraid", "scared", "confused", "lost", "stuck", "broken", "open", "closed", "full", "empty", "new",
    "old", "big", "small", "long", "short", "fast", "slow", "hard", "easy", "clear", "loud", "quiet", "muted",
    "unmuted", "online", "offline", "available", "unavailable", "interested", "curious", "surprised", "impressed",
    "able", "unable", "willing", "supposed", "allowed", "welcome", "home", "office", "meeting", "call", "phone",
    "morning", "afternoon", "evening", "night", "day", "week", "month", "year", "time", "minute", "second", "hour",
    "monday", "tuesday", "wednesday", "thursday", "friday", "saturday", "sunday",
    "january", "february", "march", "april", "may", "june", "july", "august", "september", "october", "november", "december",
    "how", "what", "when", "where", "why", "who", "whom", "which", "whose",
    "can", "could", "will", "would", "shall", "should", "might", "must", "do", "does", "did", "have", "has", "had",
    "am", "is", "are", "was", "were", "be", "been", "being", "let", "lets", "let's", "gonna", "wanna", "gotta",
    "um", "uh", "ah", "oh", "hmm", "hm", "wow", "oops", "hey", "yo",
    // Greek common words / non-names
    "όλους", "ολους", "παιδιά", "παιδια", "φίλε", "φιλε", "κύριε", "κυριε", "κυρία", "κυρια", "μου", "σου", "του",
    "της", "μας", "σας", "τους", "εδώ", "εδω", "εκεί", "εκει", "καλά", "καλα", "έτοιμος", "ετοιμος", "έτοιμη", "ετοιμη",
    "πολύ", "πολυ", "πάρα", "παρα", "τώρα", "τωρα", "σήμερα", "σημερα", "αύριο", "αυριο", "εντάξει", "ενταξει", "ναι", "όχι", "οχι",
    // Spanish common words / non-names
    "todos", "todas", "chicos", "chicas", "equipo", "amigo", "amigos", "señor", "senor", "señora", "senora",
    "bien", "mal", "aquí", "aqui", "listo", "lista", "nuevo", "nueva", "ocupado", "ocupada", "feliz", "seguro", "segura",
    "de", "del", "la", "el", "un", "una", "los", "las", "por", "para", "con", "sin", "que", "qué", "como", "cómo", "muchas", "mucho",
    // Persian common words / non-names
    "خوب", "خوبم", "خوبی", "خوبین", "خوبید", "عالی", "آماده", "اینجا", "اونجا", "موافق", "مطمئن", "شرمنده", "ببخشید",
    "مشغول", "خوشحال", "نگران", "راستش", "همگی", "بچه‌ها", "بچه", "دوستان", "عزیز", "عزیزم", "جان", "آقا", "آقای", "خانم",
    "عرض", "علیکم", "حالت", "حالتون", "وقت", "صبح", "عصر", "شب", "بله", "آره", "نه", "مرسی", "ممنون", "تشکر", "خیلی", "همه",
    // Chinese common words / non-names
    "好的", "真的", "不是", "觉得", "这样", "那样", "这个", "那个", "大家", "我们", "你们", "他们", "她们", "自己",
    "老板", "同事", "朋友", "老师", "各位", "今天", "明天", "现在", "已经", "可以", "应该", "非常", "有点", "比较",
];

const WINDOW_NON_PERSON_WORDS: &[&str] = &[
    "meeting", "call", "calls", "chat", "chats", "teams", "zoom", "webex", "slack", "huddle", "calendar",
    "activity", "files", "assignments", "planner", "approvals", "workflows", "apps", "notifications",
    "sync", "standup", "stand-up", "review", "planning", "sprint", "weekly", "daily", "monthly", "quarterly",
    "annual", "project", "budget", "launch", "release", "status", "update", "updates", "demo", "interview",
    "onboarding", "training", "workshop", "webinar", "townhall", "all-hands", "check-in", "checkin",
    "catchup", "catch-up", "retro", "retrospective", "kickoff", "grooming", "triage", "support", "ticket",
    "sales", "marketing", "engineering", "product", "design", "finance", "legal", "hr", "operations", "ops",
    "general", "lobby", "waiting", "room", "screen", "sharing", "recording", "audio", "video", "phone",
    "link", "settings", "home", "inbox", "microsoft", "google", "meet", "now", "new", "untitled", "personal",
    "work", "office", "company", "team", "group", "everyone", "channel", "voice", "stage", "direct",
    "message", "messages", "search", "help", "about", "client", "workplace", "desktop", "app", "window",
    "ringcentral", "dialpad", "discord", "whatsapp", "telegram", "skype", "chime", "gotomeeting", "vonage",
    "aircall", "nextiva", "openphone", "genesys", "talkdesk", "bluejeans", "jitsi", "whereby", "seda",
    "q1", "q2", "q3", "q4", "fy", "roadmap", "architecture", "discussion", "session", "briefing", "debrief",
    "one-on-one", "1on1", "1-on-1", "1:1", "all", "hands", "staff", "board", "exec", "executive", "client",
    "customer", "partner", "vendor", "account", "billing", "invoice", "contract", "proposal", "pitch",
];

fn matches_user_name(candidate: &str, my_name: &str) -> bool {
    let my = my_name.trim().to_lowercase();
    if my.is_empty() {
        return false;
    }
    let cand = candidate.trim().to_lowercase();
    if cand == my {
        return true;
    }
    let my_words: Vec<&str> = my.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect();
    let cand_words: Vec<&str> = cand.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect();
    !cand_words.is_empty() && cand_words.iter().all(|w| my_words.contains(w))
}

fn is_cjk(c: char) -> bool {
    matches!(c, '\u{4E00}'..='\u{9FFF}' | '\u{3400}'..='\u{4DBF}')
}

fn clean_name_token(raw: &str) -> &str {
    raw.trim_matches(|c: char| !c.is_alphabetic() && c != '-' && c != '\'')
}

fn is_valid_single_name(token: &str, require_capitalized_latin: bool, my_name: &str) -> bool {
    let chars: Vec<char> = token.chars().collect();
    if chars.is_empty() || chars.len() > 24 {
        return false;
    }
    let has_cjk = chars.iter().any(|&c| is_cjk(c));
    if has_cjk {
        if chars.len() < 2 || chars.len() > 4 || !chars.iter().all(|&c| is_cjk(c)) {
            return false;
        }
    } else {
        if chars.len() < 2 {
            return false;
        }
        if !chars.iter().all(|&c| c.is_alphabetic() || c == '-' || c == '\'' || c == '\u{200c}') {
            return false;
        }
        // For Latin names, require Title Case (first letter uppercase, not ALL-CAPS acronym like "FYI"/"CEO").
        let is_latin = chars[0].is_ascii_alphabetic() || ('\u{00C0}'..='\u{024F}').contains(&chars[0]);
        if is_latin {
            if require_capitalized_latin && !chars[0].is_uppercase() {
                return false;
            }
            if chars.len() >= 2 && chars.iter().filter(|c| c.is_alphabetic()).all(|c| c.is_uppercase()) {
                return false;
            }
        }
    }
    let low = token.to_lowercase();
    if NAME_STOPWORDS.contains(&low.as_str()) || WINDOW_NON_PERSON_WORDS.contains(&low.as_str()) {
        return false;
    }
    if matches_user_name(token, my_name) {
        return false;
    }
    true
}

fn normalize_name_case(token: &str) -> String {
    let mut chars = token.chars();
    let Some(first) = chars.next() else { return String::new() };
    let rest: String = chars.collect();
    let is_latin = first.is_ascii_alphabetic() || ('\u{00C0}'..='\u{024F}').contains(&first);
    let is_greek = ('\u{0370}'..='\u{03FF}').contains(&first);
    if is_latin || is_greek {
        format!("{}{}", first.to_uppercase(), rest)
    } else {
        token.to_string()
    }
}

/// Extract a leading first-name token from `rest` (right after an intro/greeting cue).
fn take_leading_name(rest: &str, require_cap: bool, my_name: &str) -> Option<String> {
    let rest = rest.trim_start_matches(|c: char| c.is_whitespace() || matches!(c, ',' | ':' | '-' | '—' | '–' | '،'));
    if rest.is_empty() {
        return None;
    }
    // Chinese names have no spaces after 我是 / 我叫.
    let first_ch = rest.chars().next()?;
    if is_cjk(first_ch) {
        let taken: String = rest.chars().take_while(|&c| is_cjk(c)).take(3).collect();
        // Prefer 2-3 char Chinese name if cleanly bounded by punctuation or end of utterance.
        let after = &rest[taken.len()..];
        let bounded_end = after.is_empty()
            || after.starts_with(|c: char| c.is_whitespace() || matches!(c, '，' | '。' | ',' | '.' | '!' | '！' | '?' | '？' | '：' | ':'));
        if bounded_end && is_valid_single_name(&taken, false, my_name) {
            return Some(taken);
        }
        return None;
    }
    let raw_word = rest.split_whitespace().next()?;
    let word = clean_name_token(raw_word);
    // Reject possessives like "Alex's" (talking *about* someone, not addressing/introducing).
    if word.ends_with("'s") || word.ends_with("’s") {
        return None;
    }
    if is_valid_single_name(word, require_cap, my_name) {
        Some(normalize_name_case(word))
    } else {
        None
    }
}

fn find_cue_after<'a>(text: &'a str, cue: &str) -> Option<&'a str> {
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let lower: Vec<char> = chars.iter().map(|(_, c)| c.to_lowercase().next().unwrap_or(*c)).collect();
    let needle: Vec<char> = cue.chars().map(|c| c.to_lowercase().next().unwrap_or(c)).collect();
    if needle.is_empty() || needle.len() > lower.len() {
        return None;
    }
    for i in 0..=lower.len() - needle.len() {
        if lower[i..i + needle.len()] == needle[..] {
            let before_ok = i == 0 || !chars[i - 1].1.is_alphanumeric();
            if before_ok {
                let end_char_idx = i + needle.len();
                let byte_end = if end_char_idx < chars.len() { chars[end_char_idx].0 } else { text.len() };
                return Some(&text[byte_end..]);
            }
        }
    }
    None
}

/// Extract a self-introduction name from `trimmed` ("Hi, this is Nikos", "My name is Maria",
/// "Alex speaking", "Καλημέρα, είμαι ο Γιώργος", "Hola, soy Sofía", "من رضا هستم", "我是张伟").
fn extract_self_intro_name(trimmed: &str, exclude: &[String]) -> Option<String> {
    let excluded = |cand: &str| exclude.iter().any(|e| matches_user_name(cand, e));
    let take_clean = |rest: &str, req_cap: bool| -> Option<String> {
        let name = take_leading_name(rest, req_cap, "")?;
        if excluded(&name) { None } else { Some(name) }
    };
    // 1. Explicit self-introductions (highest confidence, work anywhere in the utterance)
    for cue in [
        "my name is ",
        "my name's ",
        "this is ",
        "με λένε ",
        "με λενε ",
        "το όνομά μου είναι ",
        "το ονομα μου ειναι ",
        "είμαι ο ",
        "είμαι η ",
        "ειμαι ο ",
        "ειμαι η ",
        "εδώ ο ",
        "εδώ η ",
        "me llamo ",
        "mi nombre es ",
        "habla ",
        "اسم من ",
        "اسمم ",
        "我叫",
    ] {
        if let Some(rest) = find_cue_after(trimmed, cue) {
            let req_cap = cue == "this is ";
            if let Some(name) = take_clean(rest, req_cap) {
                return Some(name);
            }
        }
    }
    // 2. Greeting-gated self-introductions ("Hi, I'm Alex", "Hello, it's Maria", "Hola, soy Diego", "我是张伟")
    let starts_greeting = [
        "hi", "hey", "hello", "good morning", "good afternoon", "good evening",
        "hola", "buenos días", "buenos dias", "buenas tardes", "buenas",
        "γεια", "καλημέρα", "καλημερα", "καλησπέρα", "καλησπερα",
        "سلام", "你好", "您好", "嗨",
    ]
    .iter()
    .any(|g| strip_ci_prefix(trimmed, g).is_some_and(|r| is_sep_or_end(r, g.chars().any(is_cjk))));

    for cue in ["i'm ", "i am ", "it's ", "soy ", "我是"] {
        if let Some(rest) = find_cue_after(trimmed, cue) {
            let has_call_tail = {
                let low = rest.to_lowercase();
                low.contains(" calling") || low.contains(" speaking") || low.contains(" from ") || low.contains(" here")
            };
            if starts_greeting || has_call_tail {
                if let Some(name) = take_clean(rest, true) {
                    return Some(name);
                }
            }
        }
    }
    // 3. "<Name> speaking" / "<Name> here" (e.g. "Nikos speaking", "Hi, Alex here")
    let words: Vec<&str> = trimmed.split_whitespace().collect();
    for w_idx in 1..words.len() {
        let cur = clean_name_token(words[w_idx]).to_lowercase();
        if cur == "speaking" || (cur == "here" && w_idx <= 3) {
            let prev = clean_name_token(words[w_idx - 1]);
            if is_valid_single_name(prev, true, "") && !excluded(prev) {
                return Some(normalize_name_case(prev));
            }
        }
    }
    // 4. Persian: "من <Name> هستم" or "سلام، <Name> هستم"
    if let Some(rest) = find_cue_after(trimmed, "من ") {
        let parts: Vec<&str> = rest.split_whitespace().collect();
        if parts.len() >= 2 && matches!(clean_name_token(parts[1]), "هستم" | "صحبت") {
            let cand = clean_name_token(parts[0]);
            if is_valid_single_name(cand, false, "") && !excluded(cand) {
                return Some(cand.to_string());
            }
        }
    }
    if starts_greeting {
        for w_idx in 1..words.len().min(4) {
            if clean_name_token(words[w_idx]) == "هستم" {
                let prev = clean_name_token(words[w_idx - 1]);
                if is_valid_single_name(prev, false, "") && !excluded(prev) {
                    return Some(prev.to_string());
                }
            }
        }
    }
    None
}

/// Extract a name directly greeted in `trimmed` ("Hey Maria", "Good morning Nikos", "Thanks Alex"),
/// strictly rejecting self-introductions like "Hello, Moe speaking" or "Hi, John from Acme".
fn extract_greeted_name(trimmed: &str, exclude: &[String]) -> Option<String> {
    let excluded = |cand: &str| exclude.iter().any(|e| matches_user_name(cand, e));
    for cue in [
        "good morning ",
        "good afternoon ",
        "good evening ",
        "nice to meet you ",
        "thank you ",
        "thanks ",
        "hello ",
        "hey ",
        "hi ",
        "bye ",
        "goodbye ",
        "see you ",
        "γεια σου ",
        "καλημέρα ",
        "καλημερα ",
        "καλησπέρα ",
        "καλησπερα ",
        "ευχαριστώ ",
        "ευχαριστω ",
        "buenos días ",
        "buenos dias ",
        "buenas tardes ",
        "hola ",
        "gracias ",
        "سلام آقای ",
        "سلام خانم ",
        "سلام ",
        "ممنون ",
        "مرسی ",
    ] {
        if let Some(rest) = find_cue_after(trimmed, cue) {
            let rest_clean = rest.trim_start_matches(|c: char| c.is_whitespace() || matches!(c, ',' | ':' | '-' | '—' | '–' | '،'));
            // Guard: if the speaker is introducing THEMSELVES right after a greeting
            // ("Hello, Moe speaking", "Hi, John here", "Good morning, Alex calling from..."),
            // that name is the SPEAKER's own name, NOT the person they are greeting!
            let words: Vec<&str> = rest_clean.split_whitespace().collect();
            if words.len() >= 2 {
                let next_w = clean_name_token(words[1]).to_lowercase();
                if matches!(next_w.as_str(), "speaking" | "here" | "calling" | "from" | "with" | "هستم" | "صحبت") {
                    continue;
                }
            }
            let req_cap = cue.chars().next().is_some_and(|c| c.is_ascii_alphabetic());
            if let Some(name) = take_leading_name(rest_clean, req_cap, "") {
                if !excluded(&name) {
                    return Some(name);
                }
            }
        }
    }
    None
}

/// Discover the USER's own spoken name/nickname from a live transcript line so Seda NEVER
/// accidentally assigns the user's own name to the client/other speaker (even when
/// `settings.user_name` is blank or uses a formal full name while they go by a nickname):
/// - On `"You"` turns: self-introductions ("Hi, this is Moe", "Hello, Moe speaking").
/// - On `"Them"` turns: direct greetings aimed at the user ("Hey Moe, thanks for calling").
pub fn discover_my_name(who: &str, text: &str) -> Option<String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    if who == "You" {
        extract_self_intro_name(trimmed, &[])
    } else {
        extract_greeted_name(trimmed, &[])
    }
}

/// Discover the other speaker's real name from a live transcript line (zero LLM, microsecond cost),
/// excluding every known alias of the user (`my_aliases`).
pub fn discover_spoken_name_excluding(who: &str, text: &str, my_aliases: &[String]) -> Option<SpokenName> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    if who != "You" {
        extract_self_intro_name(trimmed, my_aliases).map(|name| SpokenName { name, self_intro: true })
    } else {
        extract_greeted_name(trimmed, my_aliases).map(|name| SpokenName { name, self_intro: false })
    }
}

/// Discover the other speaker's real name from a live transcript line (zero LLM, microsecond cost).
/// - On `"Them"` turns: catches self-introductions ("Hi, this is Nikos", "My name is Maria",
///   "Alex speaking", "Με λένε Νίκο", "Soy Sofía", "من رضا هستم", "我是张伟").
/// - On `"You"` turns: catches direct greetings/address ("Hey Nikos, how are you?",
///   "Good morning Maria", "Thanks Alex", "Καλημέρα Νίκο", "Hola Sofía", "سلام رضا").
#[cfg(test)]
pub fn discover_spoken_name(who: &str, text: &str, my_name: &str) -> Option<SpokenName> {
    let aliases: Vec<String> = if my_name.trim().is_empty() { Vec::new() } else { vec![my_name.to_string()] };
    discover_spoken_name_excluding(who, text, &aliases)
}

/// Extract a person's name from a 1-on-1 call window title (e.g. `"Nikos Papadopoulos | Microsoft Teams"`,
/// `"Call with Maria | Microsoft Teams"`), rejecting generic app/meeting titles.
pub fn extract_call_window_person(title: &str, my_name: &str) -> Option<String> {
    let mut s = title.trim();
    if s.is_empty() {
        return None;
    }
    let low = s.to_lowercase();
    // Never extract from idle Teams/Slack tabs like "Chat | Nikos | Microsoft Teams" or "Calendar | ..."
    for idle in [
        "chat |", "chat -", "activity |", "calendar |", "files |", "teams |",
        "assignments |", "notifications |", "planner |", "approvals |", "calls |", "apps |",
    ] {
        if low.starts_with(idle) {
            return None;
        }
    }
    // Strip known trailing app suffixes
    for suffix in [
        " | microsoft teams", " - microsoft teams", " | teams", " - teams",
        " - zoom workplace", " - zoom", " | zoom", " - phone link", " | slack", " - slack",
        " - whatsapp", " - skype", " - webex", " - ringcentral", " - google chrome", " - microsoft edge",
    ] {
        if s.to_lowercase().ends_with(suffix) {
            s = s[..s.len() - suffix.len()].trim();
            break;
        }
    }
    if s.is_empty() {
        return None;
    }
    // Strip explicit 1-on-1 call prefixes (allow 1-word name when explicitly "Call with <Name>")
    let mut explicit_call_prefix = false;
    for pfx in [
        "voice call with ", "video call with ", "phone call with ", "call with ",
        "calling ", "huddle with ", "meeting with ", "1:1 with ", "1-1 with ",
    ] {
        if let Some(rest) = strip_ci_prefix(s, pfx) {
            s = rest.trim();
            explicit_call_prefix = true;
            break;
        }
    }
    // Strip trailing "(Guest)" / "(External)" tags
    if let Some(idx) = s.find(" (") {
        let tail = s[idx..].to_lowercase();
        if tail.contains("guest") || tail.contains("external") || tail.contains("unverified") {
            s = s[..idx].trim();
        }
    }
    if s.is_empty() || s.chars().count() > 40 || s.chars().any(|c| c.is_ascii_digit() || matches!(c, ':' | '/' | '?' | '#' | '|' | '[' | ']')) {
        return None;
    }
    let words: Vec<&str> = s.split_whitespace().collect();
    if words.is_empty() || words.len() > 3 {
        return None;
    }
    // Without an explicit "Call with ..." prefix, require 2–3 words (First Last) so single-word
    // meeting subjects like "Roadmap" or "Budget" are never mistaken for a person's name.
    if !explicit_call_prefix && words.len() < 2 {
        return None;
    }
    for &w in &words {
        let cleaned = clean_name_token(w);
        if cleaned != w || !is_valid_single_name(cleaned, true, my_name) {
            return None;
        }
    }
    let joined = words.join(" ");
    if matches_user_name(&joined, my_name) {
        return None;
    }
    Some(joined)
}

/// In a multi-speaker call (2+ known attendees), check if `"You"` directly addressed one of them
/// by first name (e.g. `"Nikos, what do you think?"` or `"Thanks Maria"`).
pub fn addressed_attendee(text: &str, people: &[String]) -> Option<String> {
    if people.len() < 2 {
        return None;
    }
    let words: Vec<String> = text
        .split_whitespace()
        .map(|w| clean_name_token(w).to_lowercase())
        .filter(|w| !w.is_empty())
        .collect();
    let mut matched: Option<String> = None;
    for person in people {
        let short = display_name(person);
        if short.is_empty() {
            continue;
        }
        let target = short.to_lowercase();
        if words.iter().any(|w| w == &target) {
            if matched.is_some() {
                // Mentioned 2+ different attendees in the same line — ambiguous who replies.
                return None;
            }
            matched = Some(short);
        }
    }
    matched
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

        let zhtw = parse_translate_command("Translate to Traditional Chinese: Hello team").unwrap();
        assert_eq!(zhtw.lang_code, "zh-TW");
        assert_eq!(zhtw.body, "Hello team");
    }

    #[test]
    fn parse_appointment_and_name_matching_edge_cases() {
        // Subject containing literal `"people"` and surrogate-pair emoji must parse cleanly via serde_json.
        let appt = parse_appointment(r#"{"subject":"Hiring \"people\" \uD83D\uDE80","people":["Samantha Lee","Sam Smith"]}"#).unwrap();
        assert_eq!(appt.subject, "Hiring \"people\" 🚀");
        assert_eq!(appt.people, vec!["Samantha Lee".to_string(), "Sam Smith".to_string()]);
        // Whole-word user filtering: user "Sam" drops "Sam Smith" but keeps "Samantha Lee".
        let filtered = other_people(&appt.people, "Sam", "");
        assert_eq!(filtered, vec!["Samantha Lee".to_string()]);
        // Unicode case-folding ('İ' -> 'i' + combining dot) must not panic or misalign replace_phrase.
        let expanded = expand_snippets("İstanbul my email here", &[("my email", "sam@example.com")]);
        assert_eq!(expanded, "İstanbul sam@example.com here");
    }

    #[test]
    fn discovers_spoken_names_across_languages_and_rejects_false_positives() {
        // Self-introductions on "Them" track
        assert_eq!(
            discover_spoken_name("Them", "Hi, this is Nikos calling about the quote.", "Moe"),
            Some(SpokenName { name: "Nikos".into(), self_intro: true })
        );
        assert_eq!(
            discover_spoken_name("Them", "Hello, my name is Sarah and I'm with support.", "Moe"),
            Some(SpokenName { name: "Sarah".into(), self_intro: true })
        );
        assert_eq!(
            discover_spoken_name("Them", "Hey, I'm Alex from engineering.", "Moe"),
            Some(SpokenName { name: "Alex".into(), self_intro: true })
        );
        assert_eq!(
            discover_spoken_name("Them", "Kostas speaking, how can I help?", "Moe"),
            Some(SpokenName { name: "Kostas".into(), self_intro: true })
        );
        // Greek, Spanish, Persian, Chinese self-introductions
        assert_eq!(
            discover_spoken_name("Them", "Καλημέρα, είμαι ο Γιώργος.", "Moe"),
            Some(SpokenName { name: "Γιώργος".into(), self_intro: true })
        );
        assert_eq!(
            discover_spoken_name("Them", "Hola, soy Sofía del equipo de ventas.", "Moe"),
            Some(SpokenName { name: "Sofía".into(), self_intro: true })
        );
        assert_eq!(
            discover_spoken_name("Them", "سلام، من رضا هستم.", "Moe"),
            Some(SpokenName { name: "رضا".into(), self_intro: true })
        );
        assert_eq!(
            discover_spoken_name("Them", "你好，我是张伟。", "Moe"),
            Some(SpokenName { name: "张伟".into(), self_intro: true })
        );
        // Direct greetings from "You" track
        assert_eq!(
            discover_spoken_name("You", "Hey Maria, thanks for joining!", "Moe"),
            Some(SpokenName { name: "Maria".into(), self_intro: false })
        );
        assert_eq!(
            discover_spoken_name("You", "Good morning Nikos, can you hear me?", "Moe"),
            Some(SpokenName { name: "Nikos".into(), self_intro: false })
        );
        assert_eq!(
            discover_spoken_name("You", "Καλημέρα Ελένη, τι κάνεις;", "Moe"),
            Some(SpokenName { name: "Ελένη".into(), self_intro: false })
        );
        // Must NEVER match stopwords, status phrases, possessives, or the user's own name
        assert!(discover_spoken_name("Them", "I'm sorry I'm late, I'm muted.", "Moe").is_none());
        assert!(discover_spoken_name("Them", "Hi, I'm good, thanks for asking.", "Moe").is_none());
        assert!(discover_spoken_name("Them", "This is great, let's ship it.", "Moe").is_none());
        assert!(discover_spoken_name("Them", "It's Friday and I'm ready.", "Moe").is_none());
        assert!(discover_spoken_name("You", "Hi everyone, thanks for joining.", "Moe").is_none());
        assert!(discover_spoken_name("You", "Hey guys, can you see my screen?", "Moe").is_none());
        assert!(discover_spoken_name("You", "Hey Moe, testing mic.", "Moe Mobasheri").is_none());
        assert!(discover_spoken_name("Them", "Hi, this is Moe.", "Moe").is_none());
        assert!(discover_spoken_name("You", "Thanks Alex's team for the update.", "Moe").is_none());
        // Real bug regression: "You" introducing themselves must NEVER name the client as You!
        assert!(discover_spoken_name("You", "Hello, Moe speaking.", "").is_none());
        assert!(discover_spoken_name("You", "Good morning, Alex calling from Support.", "").is_none());
        assert!(discover_spoken_name("You", "Hi, John here.", "").is_none());
        assert_eq!(discover_my_name("You", "Hello, Moe speaking."), Some("Moe".into()));
        assert_eq!(discover_my_name("Them", "Hey Moe, thanks for calling back."), Some("Moe".into()));
        // Real bug regression: ASR garbles like "I'm a kid, man" or "This is Mon" must never become names
        assert!(discover_spoken_name("Them", "I'm a kid, man.", "Moe").is_none());
        assert!(discover_spoken_name("Them", "Hi, this is Kid.", "Moe").is_none());
        assert!(discover_spoken_name("Them", "Good morning. This is Mon calling.", "Moe").is_none());
    }

    #[test]
    fn extracts_call_window_person_and_rejects_generic_titles() {
        assert_eq!(
            extract_call_window_person("Nikos Papadopoulos | Microsoft Teams", "Moe"),
            Some("Nikos Papadopoulos".into())
        );
        assert_eq!(
            extract_call_window_person("Call with Maria | Microsoft Teams", "Moe"),
            Some("Maria".into())
        );
        assert_eq!(
            extract_call_window_person("Alex Rivera (External) - Microsoft Teams", "Moe"),
            Some("Alex Rivera".into())
        );
        // Must reject idle tabs, generic meetings, single-word non-call titles, and user's own name
        assert!(extract_call_window_person("Chat | Nikos Papadopoulos | Microsoft Teams", "Moe").is_none());
        assert!(extract_call_window_person("Calendar | Microsoft Teams", "Moe").is_none());
        assert!(extract_call_window_person("Weekly Standup | Microsoft Teams", "Moe").is_none());
        assert!(extract_call_window_person("Q4 Budget Review - Zoom", "Moe").is_none());
        assert!(extract_call_window_person("Microsoft Teams", "Moe").is_none());
        assert!(extract_call_window_person("Roadmap | Microsoft Teams", "Moe").is_none());
        assert!(extract_call_window_person("Moe Mobasheri | Microsoft Teams", "Moe").is_none());
    }

    #[test]
    fn addressed_attendee_picks_single_named_participant() {
        let people = vec!["Nikos Papadopoulos".into(), "Maria Lopez".into()];
        assert_eq!(addressed_attendee("Nikos, what do you think about the timeline?", &people), Some("Nikos".into()));
        assert_eq!(addressed_attendee("Thanks Maria!", &people), Some("Maria".into()));
        // Both named in one turn -> ambiguous -> None
        assert_eq!(addressed_attendee("Nikos and Maria, can you check this?", &people), None);
        assert_eq!(addressed_attendee("Let's review the slides.", &people), None);
    }
}
