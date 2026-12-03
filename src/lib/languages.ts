/** Spoken language choices. "auto" lets Whisper large-v3-turbo detect any of 99+ languages
 *  automatically; Persian ("fa") uses its own fine-tuned model; the rest share the multilingual model. */
export const LANGUAGES: { code: string; name: string; native: string; rtl?: boolean }[] = [
  { code: "auto", name: "Any language (99+)", native: "Auto-detect" },
  { code: "en", name: "English", native: "English" },
  { code: "es", name: "Spanish", native: "Español" },
  { code: "fr", name: "French", native: "Français" },
  { code: "de", name: "German", native: "Deutsch" },
  { code: "fa", name: "Persian", native: "فارسی", rtl: true },
  { code: "ar", name: "Arabic", native: "العربية", rtl: true },
  { code: "zh", name: "Chinese", native: "中文" },
  { code: "ja", name: "Japanese", native: "日本語" },
  { code: "ko", name: "Korean", native: "한국어" },
  { code: "hi", name: "Hindi", native: "हिन्दी" },
  { code: "pt", name: "Portuguese", native: "Português" },
  { code: "it", name: "Italian", native: "Italiano" },
  { code: "ru", name: "Russian", native: "Русский" },
  { code: "tr", name: "Turkish", native: "Türkçe" },
  { code: "nl", name: "Dutch", native: "Nederlands" },
  { code: "pl", name: "Polish", native: "Polski" },
  { code: "uk", name: "Ukrainian", native: "Українська" },
  { code: "ur", name: "Urdu", native: "اردو", rtl: true },
  { code: "he", name: "Hebrew", native: "עברית", rtl: true },
  { code: "el", name: "Greek", native: "Ελληνικά" },
  { code: "vi", name: "Vietnamese", native: "Tiếng Việt" },
  { code: "id", name: "Indonesian", native: "Bahasa Indonesia" },
];

export const languageByCode = (code: string) => LANGUAGES.find((l) => l.code === code);
export const languageName = (code: string) => languageByCode(code)?.name ?? code;
export const isRtlLanguage = (code: string) => !!languageByCode(code)?.rtl;
