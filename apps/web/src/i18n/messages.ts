export interface PluralForms {
  readonly zero?: string;
  readonly one?: string;
  readonly two?: string;
  readonly few?: string;
  readonly many?: string;
  readonly other: string;
}

export type MessageSource = string | PluralForms;

export interface Message<S extends MessageSource = MessageSource> {
  readonly id: string;
  readonly source: S;
}

export type Catalog = Readonly<
  Record<string, Readonly<Record<string, MessageSource>>>
>;

type SourceText<S extends MessageSource> = S extends string
  ? S
  : S[keyof S] & string;

type PlaceholderNames<Text extends string> =
  Text extends `${string}{${infer Name}}${infer Rest}`
    ? Name | PlaceholderNames<Rest>
    : never;

type TagNames<Text extends string> =
  Text extends `${string}<${infer Name}>${infer Rest}`
    ? (Name extends `/${string}` ? never : Name) | TagNames<Rest>
    : never;

export type MessageValues<S extends MessageSource> = {
  readonly [Name in PlaceholderNames<SourceText<S>>]: string | number;
} & (S extends string ? unknown : { readonly count: number });

export type MessageTags<S extends MessageSource> = TagNames<SourceText<S>>;

export type MessageArguments<S extends MessageSource> = [
  keyof MessageValues<S>,
] extends [never]
  ? []
  : [values: MessageValues<S>];

/** 按命名空间和英文词条返回带类型约束的消息表。 */
export function defineMessages<
  const Source extends Readonly<Record<string, MessageSource>>,
>(
  namespace: string,
  source: Source,
): { readonly [Name in keyof Source]: Message<Source[Name]> } {
  return Object.fromEntries(
    Object.entries(source).map(([name, text]) => [
      name,
      { id: `${namespace}.${name}`, source: text },
    ]),
  ) as { readonly [Name in keyof Source]: Message<Source[Name]> };
}

export interface MessagePart {
  readonly tag?: string;
  readonly text: string;
}

interface LanguageRules {
  readonly numbers: Intl.NumberFormat;
  readonly plurals: Intl.PluralRules;
}

const languageRules = new Map<string, LanguageRules>();

/** 根据语言标签返回缓存的数字与复数规则。 */
function rulesFor(language: string) {
  let rules = languageRules.get(language);
  if (!rules) {
    rules = {
      numbers: new Intl.NumberFormat(language),
      plurals: new Intl.PluralRules(language),
    };
    languageRules.set(language, rules);
  }
  return rules;
}

/** 根据消息、语言及词典返回匹配的译文和实际语言。 */
export function resolveMessage(
  message: Message,
  language: string,
  catalog: Catalog | undefined,
): { language: string; text: MessageSource } {
  const separator = message.id.indexOf(".");
  const translated =
    catalog?.[message.id.slice(0, separator)]?.[
      message.id.slice(separator + 1)
    ];

  return translated === undefined
    ? { language: "en", text: message.source }
    : { language, text: translated };
}

interface ResolvedText {
  readonly rules: LanguageRules;
  readonly text: string;
}

/** 根据消息、语言、词典和数量返回对应复数形式及格式规则。 */
function selectText(
  message: Message,
  language: string,
  catalog: Catalog | undefined,
  values: Readonly<Record<string, string | number>>,
): ResolvedText {
  const resolved = resolveMessage(message, language, catalog);
  const rules = rulesFor(resolved.language);
  const text =
    typeof resolved.text === "string"
      ? resolved.text
      : (resolved.text[rules.plurals.select(Number(values.count))] ??
        resolved.text.other);
  return { rules, text };
}

/** 根据文本、规则和参数返回替换占位符后的消息。 */
function interpolate(
  { rules, text }: ResolvedText,
  values: Readonly<Record<string, string | number>>,
) {
  return text.replace(/\{(\w+)\}/gu, (placeholder, name: string) => {
    const value = values[name];
    if (value === undefined) return placeholder;
    return typeof value === "number" ? rules.numbers.format(value) : value;
  });
}

/** 根据消息、语言、词典和参数返回本地化文本。 */
export function formatMessage(
  message: Message,
  language: string,
  catalog: Catalog | undefined,
  values: Readonly<Record<string, string | number>> = {},
): string {
  return interpolate(selectText(message, language, catalog, values), values);
}

/** 根据消息、语言、词典和参数返回可独立渲染的富文本片段。 */
export function formatMessageParts(
  message: Message,
  language: string,
  catalog: Catalog | undefined,
  values: Readonly<Record<string, string | number>> = {},
): MessagePart[] {
  const { rules, text } = selectText(message, language, catalog, values);
  const parts: MessagePart[] = [];
  const add = (part: string, tag?: string) => {
    if (part)
      parts.push({ tag, text: interpolate({ rules, text: part }, values) });
  };
  let end = 0;
  for (const match of text.matchAll(/<(\w+)>(.*?)<\/\1>/gsu)) {
    add(text.slice(end, match.index));
    add(match[2]!, match[1]);
    end = match.index + match[0].length;
  }
  add(text.slice(end));
  return parts;
}

export const commonMessages = defineMessages("web", {
  close: "Close",
  resizeHint: "Drag to resize, double-click to reset",
  justNow: "just now",
  bots: "Bots",
  inbox: "Inbox",
  upNext: "Up Next",
  sessions: "Sessions",
  nav: "Navigation",
  openNav: "Open navigation",
  closeNav: "Close navigation",
  language: "Language",
  loading: "Loading",
  retry: "Try again",
  error: "Unable to load this view",
  failed: "Couldn’t load data. Try again in a moment.",
  stale: "Refresh failed. Showing the last update.",
  missing: "Page not found",
  notFound: "This item is no longer available.",
  forbidden: "Open the page on the same origin as the gateway.",
  rateLimit: "Too many requests. Try again later.",
  offlineGateway: "Gateway unavailable",
  offlineHelp: "Check that the gateway is running and reachable.",
  unpaired: "Browser not paired",
  startPairing: "Pair this browser",
  unpairedHelp:
    "Paste the pairing link from Winc or sai serve, then approve the request on your computer.",
  connected: "Connected",
  chat: "Chat",
  copyFailed: "Select and copy manually",
  messageLimit: "Message too large. Shorten the text or remove an image.",
  newChat: "New chat",
  recent: "Recent chats",
  openChat: "Open chat",
  startChat: "Start and chat",
  openHistory: "Conversations",
  message: "Message",
  compose: "Write a message…",
  send: "Send",
  stop: "Stop",
  attach: "Attach image",
  removeImage: "Remove image",
  imageError: "Use PNG, JPEG or WebP images totalling up to 680 KB.",
  newLine: "Shift + Enter for a new line",
  readyChat: "What would you like to work on?",
  summarize: "Explore this project",
  summarizePrompt: "Explain this project’s purpose, structure and entry points.",
  review: "Review changes",
  reviewPrompt: "Review the current changes and point out potential bugs.",
  explain: "Explain code",
  explainPrompt: "Explain the following code and its execution flow.",
  reconnecting: "Reconnecting…",
  disconnected: "Chat disconnected",
  sendFailed: "Could not send. Your draft is still here.",
  unconfirmed: "Delivery not confirmed. Check the chat before resending.",
  copy: "Copy",
  copied: "Copied",
  submit: "Submit",
  decline: "Decline",
  yes: "Yes",
  no: "No",
  effort: "Thinking level",
  working: "Working…",
  retryConnection: "Reconnect",
  newSessionHint: "Send a message to start a chat.",
  expand: "Show conversations",
  collapse: "Hide conversations",
  botOffline: "Start this bot to continue.",
  attachmentFailed: "Could not read this image.",
  all: "All",
  online: "Online",
  offline: "Offline",
  paused: "Paused",
  unknown: "Unknown",
  allBots: "All bots",
  noBots: "No bots yet",
  noOnline: "No bots online",
  activeWorkers: "Active workers",
  workers: "Workers",
  workerCount: "{count} active",
  pending: "Pending approvals",
  pendingCount: "{count} pending",
  profile: "Bot details",
  role: "Role",
  direct: "Direct",
  coordinator: "Coordinator",
  backend: "Backend",
  model: "Model",
  started: "Started",
  updated: "Updated",
  workspace: "Workspace",
  session: "Session",
  workerEmpty: "No workers for this bot",
  activity: "Activity",
  history: "History",
  noActivity: "No activity yet",
  permission: "Awaiting permission",
  turns: "Turns",
  tools: "Tool calls",
  running: "Running",
  idle: "Idle",
  waiting_decision: "Waiting for input",
  errorState: "Error",
  stopped: "Stopped",
  completed: "Completed",
  starting: "Starting",
  user: "User",
  assistant: "Assistant",
  tool: "Tool",
  thought: "Thinking",
  plan: "Plan",
  notice: "Notice",
  more: "Show more",
  less: "Show less",
  earlier: "Show earlier activity",
  latest: "Jump to latest",
  approval: "Approval",
  egress_approval: "Network access",
  question: "Question",
  suggestion: "Suggestion",
  goal_blocked: "Goal blocked",
  expires: "Expires {time}",
  irreversible: "Irreversible action",
  noInbox: "Nothing needs your attention",
  routine: "Routine",
  look_around: "Inspection",
  memory_upkeep: "Memory upkeep",
  catchUp: "Catch-up due",
  noPlans: "No upcoming tasks",
  noSessions: "No sessions yet",
  noResults: "No matching sessions",
  searchSessions: "Search sessions",
  filterByBot: "Filter by bot",
  filterByStatus: "Filter by status",
  today: "Today",
  tomorrow: "Tomorrow",
  previous: "Back to bots",
  live: "Live",
  sessionCount: "{count} sessions",
  items: "{count} items",
  booting: "Connecting to gateway",
  upcoming: "Upcoming",
  waiting: "Waiting",
  cancelled: "Cancelled",
  failedState: "Failed",
  pendingState: "Pending",
  in_progress: "In progress",
});
