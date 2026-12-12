import {
  formatMessage,
  type Catalog,
  type Message,
  type MessageArguments,
} from "./messages";

export const LANGUAGES = [
  { tag: "en", name: "English" },
  { tag: "zh-CN", name: "\u7b80\u4f53\u4e2d\u6587" },
] as const;

export type Language = (typeof LANGUAGES)[number]["tag"];

export const SOURCE_LANGUAGE = "en" satisfies Language;

export const LANGUAGE_STORAGE_KEY = "sai.web.language";

const catalogLoaders: Record<
  Exclude<Language, typeof SOURCE_LANGUAGE>,
  () => Promise<Catalog>
> = {
  "zh-CN": async () => (await import("./locales/zh-CN.json")).default,
};

export type Translate = <M extends Message>(
  message: M,
  ...values: MessageArguments<M["source"]>
) => string;

export interface Translation {
  readonly language: Language;

  readonly catalog: Catalog | undefined;
  readonly t: Translate;
}

/** 根据语言和词典返回可订阅的翻译快照。 */
function createTranslation(
  language: Language,
  catalog: Catalog | undefined,
): Translation {
  return {
    language,
    catalog,
    t: (message, ...values) =>
      formatMessage(message, language, catalog, values[0]),
  };
}

let translation = createTranslation(SOURCE_LANGUAGE, undefined);

let latestRequest = 0;
const listeners = new Set<() => void>();

/** 判断传入的值是否为支持的语言，返回类型判断结果。 */
export function isLanguage(value: unknown): value is Language {
  return LANGUAGES.some((language) => language.tag === value);
}

/** 无参数，返回当前翻译快照。 */
export function getTranslation(): Translation {
  return translation;
}

/** 无参数，返回当前语言标签。 */
export function getLanguage(): Language {
  return translation.language;
}

/** 注册语言变化监听器，返回取消订阅函数。 */
export function subscribeToLanguage(listener: () => void): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

export const translate: Translate = (message, ...values) =>
  translation.t(message, ...values);

/** 根据语言标签返回日期与数字所用的地区标识。 */
export function formatLocale(language: Language = translation.language) {
  return language === "en" ? "en-US" : language;
}

/** 读取浏览器记住的语言，无参数，未设置时返回空值。 */
export function storedLanguage(): Language | undefined {
  try {
    const stored = localStorage.getItem(LANGUAGE_STORAGE_KEY);
    return isLanguage(stored) ? stored : undefined;
  } catch {
    return undefined;
  }
}

/** 加载指定语言并通知订阅者，返回本次选择是否生效。 */
async function showLanguage(language: Language): Promise<boolean> {
  const request = ++latestRequest;
  const catalog =
    language === SOURCE_LANGUAGE ? undefined : await catalogLoaders[language]();
  if (request !== latestRequest) return false;
  translation = createTranslation(language, catalog);
  if (typeof document !== "undefined") {
    document.documentElement.lang = language;
    loadHanFont([language, ...navigator.languages]);
  }
  for (const listener of listeners) listener();
  return true;
}

/** 切换并记住指定语言，返回切换完成的异步结果。 */
export async function setLanguage(language: Language) {
  if (!(await showLanguage(language))) return;
  try {
    localStorage.setItem(LANGUAGE_STORAGE_KEY, language);
  } catch {}
}

let followingOtherTabs = false;

/** 恢复本地设置并监听其他标签页，无参数，返回初始化完成的异步结果。 */
export async function restoreLanguage() {
  if (typeof window !== "undefined" && !followingOtherTabs) {
    followingOtherTabs = true;

    window.addEventListener("storage", (event) => {
      if (event.key !== LANGUAGE_STORAGE_KEY) return;
      void showLanguage(storedLanguage() ?? SOURCE_LANGUAGE).catch(() => {});
    });
  }
  const language = storedLanguage() ?? (prefersSimplifiedChinese(navigator.languages) ? "zh-CN" : SOURCE_LANGUAGE);
  if (!language || language === translation.language) return;
  await showLanguage(language).catch(() => {});
}

const simplifiedChineseTag = /^zh(?:-(?:cn|sg|hans)(?:-|$)|$)/u;

/** 根据语言列表返回是否需要简体中文字形。 */
export function prefersSimplifiedChinese(
  languages: readonly string[],
): boolean {
  return languages.some((tag) => simplifiedChineseTag.test(tag.toLowerCase()));
}

/** 根据语言列表按需加载中文字体，无返回值。 */
export function loadHanFont(languages: readonly string[]) {
  if (!prefersSimplifiedChinese(languages)) return;
  document.documentElement.dataset.hanFont = "sc";

  import("@fontsource-variable/noto-sans-sc").catch(() => {});
}
