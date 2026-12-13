import { en, type TranslationKey, type Translations } from "./en";
import { ca, de, es, fr, it, nl, pt, sv } from "./locales-west";
import { cs, da, el, fi, hu, nb, pl, ro } from "./locales-central-east";
import { ar, hi, ja, ko, ru, tr, uk, zh } from "./locales-global";

export type { TranslationKey, Translations };

export type LocaleCode =
  | "en"
  | "es"
  | "fr"
  | "de"
  | "it"
  | "pt"
  | "nl"
  | "ca"
  | "sv"
  | "da"
  | "nb"
  | "fi"
  | "pl"
  | "cs"
  | "ro"
  | "hu"
  | "el"
  | "tr"
  | "ru"
  | "uk"
  | "ar"
  | "zh"
  | "ja"
  | "ko"
  | "hi";

export type LanguageOption = {
  code: LocaleCode;
  nativeName: string;
  bcp47: string;
  dir: "ltr" | "rtl";
};

export const LANGUAGES: LanguageOption[] = [
  { code: "en", nativeName: "English", bcp47: "en-US", dir: "ltr" },
  { code: "es", nativeName: "Español", bcp47: "es-ES", dir: "ltr" },
  { code: "fr", nativeName: "Français", bcp47: "fr-FR", dir: "ltr" },
  { code: "de", nativeName: "Deutsch", bcp47: "de-DE", dir: "ltr" },
  { code: "it", nativeName: "Italiano", bcp47: "it-IT", dir: "ltr" },
  { code: "pt", nativeName: "Português", bcp47: "pt-PT", dir: "ltr" },
  { code: "nl", nativeName: "Nederlands", bcp47: "nl-NL", dir: "ltr" },
  { code: "ca", nativeName: "Català", bcp47: "ca-ES", dir: "ltr" },
  { code: "sv", nativeName: "Svenska", bcp47: "sv-SE", dir: "ltr" },
  { code: "da", nativeName: "Dansk", bcp47: "da-DK", dir: "ltr" },
  { code: "nb", nativeName: "Norsk bokmål", bcp47: "nb-NO", dir: "ltr" },
  { code: "fi", nativeName: "Suomi", bcp47: "fi-FI", dir: "ltr" },
  { code: "pl", nativeName: "Polski", bcp47: "pl-PL", dir: "ltr" },
  { code: "cs", nativeName: "Čeština", bcp47: "cs-CZ", dir: "ltr" },
  { code: "ro", nativeName: "Română", bcp47: "ro-RO", dir: "ltr" },
  { code: "hu", nativeName: "Magyar", bcp47: "hu-HU", dir: "ltr" },
  { code: "el", nativeName: "Ελληνικά", bcp47: "el-GR", dir: "ltr" },
  { code: "tr", nativeName: "Türkçe", bcp47: "tr-TR", dir: "ltr" },
  { code: "ru", nativeName: "Русский", bcp47: "ru-RU", dir: "ltr" },
  { code: "uk", nativeName: "Українська", bcp47: "uk-UA", dir: "ltr" },
  { code: "ar", nativeName: "العربية", bcp47: "ar", dir: "rtl" },
  { code: "zh", nativeName: "中文", bcp47: "zh-CN", dir: "ltr" },
  { code: "ja", nativeName: "日本語", bcp47: "ja-JP", dir: "ltr" },
  { code: "ko", nativeName: "한국어", bcp47: "ko-KR", dir: "ltr" },
  { code: "hi", nativeName: "हिन्दी", bcp47: "hi-IN", dir: "ltr" },
];

const DICTIONARIES: Record<LocaleCode, Translations> = {
  en,
  es,
  fr,
  de,
  it,
  pt,
  nl,
  ca,
  sv,
  da,
  nb,
  fi,
  pl,
  cs,
  ro,
  hu,
  el,
  tr,
  ru,
  uk,
  ar,
  zh,
  ja,
  ko,
  hi,
};

const STORAGE_KEY = "reader-language";

function isLocaleCode(value: string): value is LocaleCode {
  return Object.prototype.hasOwnProperty.call(DICTIONARIES, value);
}

export function getInitialLocale(): LocaleCode {
  try {
    const saved = window.localStorage.getItem(STORAGE_KEY);
    if (saved && isLocaleCode(saved)) return saved;
  } catch {
    // Fallback to browser language when storage is unavailable.
  }

  const browserLocales = typeof navigator !== "undefined"
    ? (navigator.languages?.length ? navigator.languages : [navigator.language])
    : [];
  for (const raw of browserLocales) {
    if (!raw) continue;
    const base = raw.toLowerCase().split("-")[0];
    if (base === "no") return "nb";
    if (isLocaleCode(base)) return base;
  }
  return "en";
}

export function saveLocale(locale: LocaleCode): void {
  try {
    window.localStorage.setItem(STORAGE_KEY, locale);
  } catch {
    // Language selection still works for the current session.
  }
}

export function getLocaleMeta(locale: LocaleCode): LanguageOption {
  return LANGUAGES.find((item) => item.code === locale) || LANGUAGES[0];
}

export type Translator = (
  key: TranslationKey,
  params?: Record<string, string | number>,
) => string;

export function createTranslator(locale: LocaleCode): Translator {
  const dict = DICTIONARIES[locale] || en;
  return (key, params) => {
    const template = dict[key] ?? en[key] ?? key;
    if (!params) return template;
    return template.replace(/\{(\w+)\}/g, (match, name: string) =>
      Object.prototype.hasOwnProperty.call(params, name) ? String(params[name]) : match,
    );
  };
}
