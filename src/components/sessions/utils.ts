import type { ReactNode } from "react";
import { createElement } from "react";
import type { AppId } from "@/lib/api";
import { isWindows } from "@/lib/platform";
import type { SessionMeta, SessionTextRange } from "@/types";

const CODEX_IDE_CONTEXT_PREFIX = "# Context from my IDE setup:";
const CODEX_REQUEST_MARKER = "my request for codex";

export const UNKNOWN_PROJECT_DIR_KEY = "__unknown_project_dir__";

/** 会话来源：19 个应用（Claude Desktop 没有自己的会话记录，用 Claude Code 的）。 */
export const SESSION_APP_IDS = [
  "claude",
  "codex",
  "opencode",
  "hermes",
  "gemini",
  "pi",
  "omp",
  "grokbuild",
  "openclaw",
  "mcode",
  "kimi",
  "codebuddy",
  "dsh",
  "agy",
  "copilot",
  "workbuddy",
  "zcode",
  "qoder",
  "stepcode",
] as const satisfies readonly AppId[];

export type SessionAppId = (typeof SESSION_APP_IDS)[number];

export const isSessionAppId = (value: string): value is SessionAppId =>
  (SESSION_APP_IDS as readonly string[]).includes(value);

/** 「会话记录在哪里」对话框：各来源的默认位置（改过配置目录的按改过的读）。 */
export const SESSION_SOURCE_PATHS: Record<SessionAppId, string[]> = {
  claude: ["~/.claude/projects"],
  codex: ["~/.codex/sessions", "~/.codex/archived_sessions"],
  gemini: ["~/.gemini/tmp/<project>/chats"],
  grokbuild: ["~/.grok/sessions", "~/.grok/archived_sessions"],
  opencode: ["~/.local/share/opencode"],
  openclaw: [
    "~/.openclaw/agents/<agent>/agent/openclaw-agent.sqlite",
    "~/.openclaw/agents/<agent>/sessions",
  ],
  hermes: ["~/.hermes/state.db", "~/.hermes/sessions"],
  pi: ["~/.pi/agent/sessions"],
  omp: ["~/.omp/agent/sessions"],
  mcode: ["~/.minimax"],
  kimi: ["~/.kimi-code/sessions"],
  codebuddy: ["~/.codebuddy/projects"],
  dsh: ["~/.dsh/sessions/<project>/<session>/session.v*.jsonl[.zstd]"],
  workbuddy: ["~/.workbuddy/projects", "~/.workbuddy-ai/projects"],
  zcode: ["~/.zcode/cli/db/db.sqlite"],
  // 国际版和国内版的会话都列出来
  qoder: ["~/.qoder/projects", "~/.qoder-cn/projects"],
  agy: [
    "~/.gemini/antigravity-cli/brain/<conversation>/.system_generated/logs",
    "~/.gemini/antigravity/brain/<conversation>/.system_generated/logs",
    "~/.gemini/antigravity-ide/brain/<conversation>/.system_generated/logs",
    "~/.gemini/antigravity-acp/brain/<conversation>/.system_generated/logs",
    "~/.t3/userdata/providers/antigravity/<instance>/antigravity-acp/brain/<conversation>/.system_generated/logs",
    "<app data>/orca/agy-sessions/<chat>/brain/<conversation>/.system_generated/logs",
  ],
  copilot: ["~/.copilot/session-state"],
  stepcode: ["~/.stepcode/agent/sessions"],
};

export interface SessionDirectoryGroup {
  key: string;
  projectDir: string | null;
  label: string;
  sessions: SessionMeta[];
}

export interface SessionProviderGroup {
  providerId: string;
  sessions: SessionMeta[];
  directories: SessionDirectoryGroup[];
}

export interface SessionProjectGroup {
  key: string;
  projectDir: string | null;
  label: string;
  sessions: SessionMeta[];
  providerIds: string[];
  workspaceDirs: string[];
  /** Newest session activity in the group (ms); used by upstream time labels. */
  latest: number;
}

export type SessionTimeBucket = "today" | "yesterday" | "thisWeek" | "earlier";

export interface SessionTimeGroup {
  bucket: SessionTimeBucket;
  sessions: SessionMeta[];
}

const getCodexRequestHeadingPayload = (lineText: string) => {
  if (!lineText.startsWith("#")) return null;

  const heading = lineText.replace(/^#+\s*/, "");
  const suffix = heading.toLowerCase().startsWith(CODEX_REQUEST_MARKER)
    ? heading.slice(CODEX_REQUEST_MARKER.length).trimStart()
    : null;

  if (suffix === null) return null;
  if (!suffix) return "";
  if (!/^[:：\-—]/.test(suffix)) return null;

  return suffix.replace(/^[:：\-—\s]+/, "").trim();
};

const extractCodexPromptFromIdeContext = (content: string) => {
  const trimmed = content.trim();
  if (!trimmed.startsWith(CODEX_IDE_CONTEXT_PREFIX)) {
    return null;
  }

  // VS Code injects the real prompt as the LAST "## My request for Codex:"
  // section, so keep the final matching heading. Earlier matches can be
  // headings that live inside the active selection / open file content.
  // Trade-off: if the request body itself repeats the heading, the preview
  // truncates to its trailing part (rare; see sessionUtils.test.ts).
  const lines = trimmed.replace(/\r\n/g, "\n").split("\n");
  let prompt: string | null = null;
  for (const [index, line] of lines.entries()) {
    const inlinePrompt = getCodexRequestHeadingPayload(line.trim());
    if (inlinePrompt === null) continue;

    if (inlinePrompt) {
      prompt = inlinePrompt;
      continue;
    }

    const followingPrompt = lines
      .slice(index + 1)
      .join("\n")
      .trim();
    prompt = followingPrompt || null;
  }

  return prompt;
};

export const getSessionKey = (session: SessionMeta) =>
  `${session.providerId}:${session.sessionId}:${session.sourcePath ?? ""}`;

export const getSessionTime = (session: SessionMeta) =>
  session.lastActiveAt ?? session.createdAt ?? 0;

export const sortSessionsByTime = (sessions: SessionMeta[]) =>
  [...sessions].sort((a, b) => getSessionTime(b) - getSessionTime(a));

/** Codex / Grok Build 把归档的会话放在 archived_sessions 目录下；Antigravity 与 WorkBuddy 桌面端由后端读取原生归档状态。 */
export const isArchivedSession = (session: SessionMeta) =>
  session.archived === true ||
  ((session.providerId === "codex" || session.providerId === "grokbuild") &&
    /[\\/]archived_sessions[\\/]/.test(session.sourcePath ?? ""));

export const normalizeProjectDir = (projectDir?: string | null) => {
  const trimmed = projectDir?.trim().replace(/[\\/]+$/, "") || "";
  return trimmed || null;
};

export const getSessionDirectoryGroupKey = (
  providerId: string,
  projectDir?: string | null,
) => {
  const trimmed = projectDir?.trim();
  return `${providerId}:${trimmed || UNKNOWN_PROJECT_DIR_KEY}`;
};

const WTS_WORKTREE_MARKERS = ["-wt-", "-main-", "-task-"] as const;

const CENTRALIZED_WORKTREE_PATTERNS = [
  /^(.+[\\/]\.gemini[\\/]antigravity[\\/]worktrees)[\\/]([^\\/]+)[\\/]([^\\/]+)$/,
  /^(.+[\\/]WorkBuddy(?: AI)?[\\/]Worktrees)[\\/]([^\\/]+)[\\/]([^\\/]+)$/,
  /^(.+[\\/]\.codebuddy[\\/]worktrees)[\\/]([^\\/]+)[\\/]([^\\/]+)$/,
] as const;

export interface WtsProjectIdentity {
  key: string;
  canonicalDir: string | null;
  label: string;
  worktreeSlug: string | null;
}

export interface ProjectIdentityOptions {
  caseInsensitive?: boolean;
  knownRepoDirs?: ReadonlyMap<string, string>;
}

const foldProjectGroupKey = (key: string) => key.toLowerCase();

const foldIfNeeded = (key: string, caseInsensitive?: boolean) =>
  caseInsensitive ? foldProjectGroupKey(key) : key;

const sameWorkspaceDir = (
  left: string,
  right: string,
  caseInsensitive?: boolean,
) =>
  caseInsensitive ? left.toLowerCase() === right.toLowerCase() : left === right;

const matchCentralizedWorktree = (normalized: string) => {
  for (const pattern of CENTRALIZED_WORKTREE_PATTERNS) {
    const match = normalized.match(pattern);
    if (match) {
      return { root: match[1], repo: match[2], slug: match[3] };
    }
  }
  return null;
};

export const buildKnownRepoDirs = (
  sessions: SessionMeta[],
  options?: ProjectIdentityOptions,
): Map<string, string> => {
  const candidates = new Map<string, string | null>();

  for (const session of sessions) {
    const normalized = normalizeProjectDir(session.projectDir);
    if (!normalized || matchCentralizedWorktree(normalized)) {
      continue;
    }
    const identity = resolveWtsProjectIdentity(normalized, {
      caseInsensitive: options?.caseInsensitive,
    });
    const canonicalDir = identity.canonicalDir;
    if (!canonicalDir) {
      continue;
    }
    const base = getBaseName(canonicalDir);
    if (!base) {
      continue;
    }
    const lookupKey = foldIfNeeded(base, options?.caseInsensitive);
    if (!candidates.has(lookupKey)) {
      candidates.set(lookupKey, canonicalDir);
    } else {
      const existing = candidates.get(lookupKey);
      if (
        existing !== null &&
        existing !== undefined &&
        !sameWorkspaceDir(existing, canonicalDir, options?.caseInsensitive) &&
        getProjectDirKey(existing) !== getProjectDirKey(canonicalDir)
      ) {
        candidates.set(lookupKey, null);
      }
    }
  }

  const result = new Map<string, string>();
  for (const [key, dir] of candidates) {
    if (dir !== null) {
      result.set(key, dir);
    }
  }
  return result;
};

export const resolveWtsProjectIdentity = (
  projectDir?: string | null,
  options?: ProjectIdentityOptions,
): WtsProjectIdentity => {
  const normalized = normalizeProjectDir(projectDir);
  if (!normalized) {
    return {
      key: UNKNOWN_PROJECT_DIR_KEY,
      canonicalDir: null,
      label: "",
      worktreeSlug: null,
    };
  }

  const centralizedMatch = matchCentralizedWorktree(normalized);
  if (centralizedMatch) {
    const { root, repo, slug } = centralizedMatch;
    const lookupKey = foldIfNeeded(repo, options?.caseInsensitive);
    const mainDir = options?.knownRepoDirs?.get(lookupKey);
    if (mainDir) {
      return {
        key: foldIfNeeded(mainDir, options?.caseInsensitive),
        canonicalDir: mainDir,
        label: repo,
        worktreeSlug: slug,
      };
    }
    const sepIndex = Math.max(
      normalized.lastIndexOf("/"),
      normalized.lastIndexOf("\\"),
    );
    const sep = sepIndex >= 0 ? normalized[sepIndex] : "/";
    return {
      key: foldIfNeeded(`${root}${sep}${repo}`, options?.caseInsensitive),
      canonicalDir: normalized,
      label: repo,
      worktreeSlug: slug,
    };
  }

  const codebuddyMatch = normalized.match(
    /^(.+)[\\/]\.codebuddy[\\/]worktrees[\\/]([^\\/]+)$/,
  );
  if (codebuddyMatch) {
    const repo = codebuddyMatch[1];
    const slug = codebuddyMatch[2];
    const identity = {
      key: repo,
      canonicalDir: repo,
      label: getBaseName(repo) || repo,
      worktreeSlug: slug,
    };
    return options?.caseInsensitive
      ? { ...identity, key: foldProjectGroupKey(identity.key) }
      : identity;
  }

  const sepIndex = Math.max(
    normalized.lastIndexOf("/"),
    normalized.lastIndexOf("\\"),
  );
  const parent = sepIndex >= 0 ? normalized.slice(0, sepIndex) : "";
  const base = sepIndex >= 0 ? normalized.slice(sepIndex + 1) : normalized;
  const sep = sepIndex >= 0 ? normalized[sepIndex] : "/";
  let markerIndex = -1;
  let matchedMarker = "";
  for (const marker of WTS_WORKTREE_MARKERS) {
    const idx = base.lastIndexOf(marker);
    if (idx > markerIndex) {
      markerIndex = idx;
      matchedMarker = marker;
    }
  }
  const repo = markerIndex > 0 ? base.slice(0, markerIndex) : "";
  const slug =
    markerIndex > 0 ? base.slice(markerIndex + matchedMarker.length) : "";

  const identity =
    repo && slug
      ? {
          key: parent ? `${parent}${sep}${repo}` : repo,
          canonicalDir: parent ? `${parent}${sep}${repo}` : repo,
          label: repo,
          worktreeSlug: slug,
        }
      : {
          key: normalized,
          canonicalDir: normalized,
          label: base,
          worktreeSlug: null,
        };

  if (options?.caseInsensitive) {
    return { ...identity, key: foldProjectGroupKey(identity.key) };
  }

  return identity;
};

export const getSessionProjectGroupKey = (
  projectDir?: string | null,
  options?: ProjectIdentityOptions,
) => resolveWtsProjectIdentity(projectDir, options).key;

export const getBaseName = (value?: string | null) => {
  if (!value) return "";
  const trimmed = value.trim();
  if (!trimmed) return "";
  const normalized = trimmed.replace(/[\\/]+$/, "");
  const parts = normalized.split(/[\\/]/).filter(Boolean);
  return parts[parts.length - 1] || trimmed;
};

/** 家目录写成 ~，路径短一些。 */
export const shortenHomePath = (value: string) =>
  value
    .replace(/^\/Users\/[^/]+(?=\/|$)/, "~")
    .replace(/^\/home\/[^/]+(?=\/|$)/, "~")
    .replace(/^[A-Za-z]:\\Users\\[^\\]+(?=\\|$)/, "~");

/** 「10月1日 08:12」这类短格式，跟随系统语言。 */
export const formatShortDateTime = (value?: number) => {
  if (!value) return "";
  return new Date(value).toLocaleString(undefined, {
    month: "short",
    day: "numeric",
    hour: "2-digit",
    minute: "2-digit",
  });
};

/** 阅读页里单条消息的时间：月日 + 时分，不是今年的再带上年份（如「10月1日 16:29」） */
export const formatMessageTime = (value?: number) => {
  if (!value) return "";
  const date = new Date(value);
  return date.toLocaleString(undefined, {
    ...(date.getFullYear() !== new Date().getFullYear()
      ? { year: "numeric" as const }
      : {}),
    month: "short",
    day: "numeric",
    hour: "2-digit",
    minute: "2-digit",
  });
};

export const formatClock = (value?: number) => {
  if (!value) return "";
  return new Date(value).toLocaleTimeString(undefined, {
    hour: "2-digit",
    minute: "2-digit",
  });
};

export const formatRelativeTime = (
  value: number | undefined,
  t: (key: string, options?: Record<string, unknown>) => string,
) => {
  if (!value) return "";
  const now = Date.now();
  const diff = now - value;
  const minutes = Math.floor(diff / 60000);
  const hours = Math.floor(diff / 3600000);
  const days = Math.floor(diff / 86400000);

  if (minutes < 1) return t("sessionManager.justNow");
  if (minutes < 60) return t("sessionManager.minutesAgo", { count: minutes });
  if (hours < 24) return t("sessionManager.hoursAgo", { count: hours });
  if (days < 7) return t("sessionManager.daysAgo", { count: days });
  return new Date(value).toLocaleDateString(undefined, {
    month: "short",
    day: "numeric",
  });
};

// 根据 providerId 获取对应的图标名称
export const getProviderIconName = (providerId: string) => {
  if (providerId === "cursor") return "cursor";
  if (providerId === "codex") return "openai";
  if (providerId === "grokbuild") return "grok";
  if (providerId === "claude") return "claude";
  if (providerId === "opencode") return "opencode";
  if (providerId === "openclaw") return "openclaw";
  return providerId;
};

export const formatSessionTitle = (session: SessionMeta) => {
  return (
    session.title ||
    getBaseName(session.projectDir) ||
    session.sessionId.slice(0, 8)
  );
};

/** 第二行的「最后：…」：summary 和标题相同时不写。 */
export const getSessionLastText = (session: SessionMeta) => {
  const summary = session.summary?.trim();
  if (!summary) return "";
  if (summary === formatSessionTitle(session).trim()) return "";
  return summary;
};

/** Normalize a directory only for grouping; keep the first observed path for display. */
const getProjectDirKey = (projectDir: string) => {
  const isWindowsPath = /^(?:[A-Za-z]:[\\/]|\\\\[^\\])/.test(projectDir);
  if (!isWindowsPath) return projectDir.replace(/(.)\/+$/, "$1");
  return projectDir
    .replace(/\//g, "\\")
    .replace(/(.)\\+$/, "$1")
    .toLowerCase();
};

export const groupSessionsByProviderAndDirectory = (
  sessions: SessionMeta[],
  unknownDirectoryLabel: string,
): SessionProviderGroup[] => {
  const providerGroups: SessionProviderGroup[] = [];
  const providerGroupMap = new Map<string, SessionProviderGroup>();
  const directoryGroupMaps = new Map<
    string,
    Map<string, SessionDirectoryGroup>
  >();

  sessions.forEach((session) => {
    let providerGroup = providerGroupMap.get(session.providerId);
    if (!providerGroup) {
      providerGroup = {
        providerId: session.providerId,
        sessions: [],
        directories: [],
      };
      providerGroupMap.set(session.providerId, providerGroup);
      providerGroups.push(providerGroup);
      directoryGroupMaps.set(session.providerId, new Map());
    }

    providerGroup.sessions.push(session);

    const trimmedProjectDir = session.projectDir?.trim() || null;
    const directoryKey = getSessionDirectoryGroupKey(
      session.providerId,
      trimmedProjectDir,
    );
    const directoryGroups = directoryGroupMaps.get(session.providerId)!;

    let directoryGroup = directoryGroups.get(directoryKey);
    if (!directoryGroup) {
      directoryGroup = {
        key: directoryKey,
        projectDir: trimmedProjectDir,
        label: trimmedProjectDir
          ? getBaseName(trimmedProjectDir) || trimmedProjectDir
          : unknownDirectoryLabel,
        sessions: [],
      };
      directoryGroups.set(directoryKey, directoryGroup);
      providerGroup.directories.push(directoryGroup);
    }

    directoryGroup.sessions.push(session);
  });

  return providerGroups;
};

/**
 * Codex 桌面版不带项目的聊天，工作目录建在 `<Documents>/Codex/<YYYY-MM-DD>/<slug>`，
 * 一次一个目录；桌面端侧栏把它们统一放在「最近」里。捕获组是 `<Documents>/Codex`。
 */
const CODEX_CHAT_DIR_RE =
  /^(.*[\\/]Documents[\\/]Codex)[\\/]\d{4}-\d{2}-\d{2}[\\/][^\\/]+[\\/]*$/i;

const CODEX_CHATS_KEY_PREFIX = "__codex_chats__:";

/**
 * 按项目目录分组（选了「全部应用」时跨应用合并）。分组及组内成员保持传入顺序。
 * Codex 桌面版不带项目的聊天合成一组（和桌面端一致），组目录显示
 * `<Documents>/Codex`。
 */
export const groupSessionsByProject = (
  sessions: SessionMeta[],
  unknownDirectoryLabel: string,
  options?: ProjectIdentityOptions & { codexChatsLabel?: string },
): SessionProjectGroup[] => {
  const projectGroups: SessionProjectGroup[] = [];
  const projectGroupMap = new Map<string, SessionProjectGroup>();
  const knownRepoDirs =
    options?.knownRepoDirs ?? buildKnownRepoDirs(sessions, options);
  const identityOptions = { ...options, knownRepoDirs };

  sessions.forEach((session) => {
    const rawDir = session.projectDir?.trim() || null;
    const codexChatsRoot = rawDir?.match(CODEX_CHAT_DIR_RE)?.[1] ?? null;
    const identity = resolveWtsProjectIdentity(
      codexChatsRoot ?? rawDir,
      identityOptions,
    );
    const projectDir = identity.canonicalDir;
    const rawKey = codexChatsRoot
      ? CODEX_CHATS_KEY_PREFIX + getProjectDirKey(codexChatsRoot)
      : projectDir
        ? getProjectDirKey(identity.key)
        : UNKNOWN_PROJECT_DIR_KEY;
    const key = options?.caseInsensitive ? rawKey.toLowerCase() : rawKey;
    const workspaceDir = normalizeProjectDir(session.projectDir);
    let projectGroup = projectGroupMap.get(key);

    if (!projectGroup) {
      projectGroup = {
        key,
        projectDir,
        label: codexChatsRoot
          ? (options?.codexChatsLabel ?? identity.label)
          : projectDir
            ? identity.label || projectDir
            : unknownDirectoryLabel,
        sessions: [],
        providerIds: [],
        workspaceDirs: [],
        latest: 0,
      };
      projectGroupMap.set(key, projectGroup);
      projectGroups.push(projectGroup);
    }

    projectGroup.sessions.push(session);
    projectGroup.latest = Math.max(
      projectGroup.latest,
      getSessionTime(session),
    );
    if (!projectGroup.providerIds.includes(session.providerId)) {
      projectGroup.providerIds.push(session.providerId);
    }
    if (
      workspaceDir &&
      !projectGroup.workspaceDirs.some((dir) =>
        sameWorkspaceDir(dir, workspaceDir, options?.caseInsensitive),
      )
    ) {
      projectGroup.workspaceDirs.push(workspaceDir);
    }
  });

  return projectGroups;
};

const CURSOR_ENVELOPE_TAGS =
  "user_info|git_status|agent_transcripts|rules|agent_skills|dynamic_tools|timestamp|system_notification|image_files|user_query";

export const extractCursorUserQuery = (content: string) => {
  let query: string | null = null;
  for (const match of content.matchAll(
    /<user_query>\s*([\s\S]*?)\s*<\/user_query>/gi,
  )) {
    const value = match[1]?.trim();
    if (value) query = value;
  }
  return query;
};

export const extractCursorDisplayContent = (content: string) => {
  const query = extractCursorUserQuery(content);
  if (query) return query;

  const remainder = content
    .replace(
      new RegExp(`<(${CURSOR_ENVELOPE_TAGS})>[\\s\\S]*?</\\1>`, "gi"),
      "",
    )
    .trim();
  if (remainder) return remainder;
  if (content.trimStart().startsWith("<")) return "";
  return content;
};

export const shouldHideCursorMessageFromToc = (content: string) => {
  const display = extractCursorDisplayContent(content);
  if (!display) return true;
  return display.startsWith("Your conversation was summarized");
};

export const extractCursorPromptPreview = (content: string) => {
  return extractCursorDisplayContent(content) || content;
};

export const shouldHideCodexMessageFromToc = (content: string) => {
  const trimmed = content.trim();
  return (
    trimmed.startsWith("# AGENTS.md instructions for ") ||
    trimmed.startsWith("<environment_context>") ||
    (trimmed.startsWith(CODEX_IDE_CONTEXT_PREFIX) &&
      !extractCodexPromptFromIdeContext(trimmed))
  );
};

export const extractCodexPromptPreview = (content: string) => {
  return extractCodexPromptFromIdeContext(content) ?? content;
};

export const formatSessionMessagePreview = (
  content: string,
  maxLength = 50,
) => {
  return (
    content.slice(0, maxLength) + (content.length > maxLength ? "..." : "")
  );
};

const startOfDay = (value: number) => {
  const date = new Date(value);
  date.setHours(0, 0, 0, 0);
  return date.getTime();
};

/** 本周从周一算起。 */
export const getSessionTimeBucket = (
  value: number,
  now = Date.now(),
): SessionTimeBucket => {
  const today = startOfDay(now);
  const day = startOfDay(value);
  if (day >= today) return "today";
  const yesterday = startOfDay(today - 12 * 3600000);
  if (day >= yesterday) return "yesterday";
  const weekday = (new Date(today).getDay() + 6) % 7; // 周一 = 0
  const weekStart = startOfDay(today - weekday * 86400000 + 12 * 3600000);
  return day >= weekStart ? "thisWeek" : "earlier";
};

/** 按时间平铺：今天 / 昨天 / 本周 / 更早（传入的会话已按时间倒序）。 */
export const groupSessionsByTime = (
  sessions: SessionMeta[],
  now = Date.now(),
): SessionTimeGroup[] => {
  const order: SessionTimeBucket[] = [
    "today",
    "yesterday",
    "thisWeek",
    "earlier",
  ];
  const buckets = new Map<SessionTimeBucket, SessionMeta[]>();
  sessions.forEach((session) => {
    const bucket = getSessionTimeBucket(getSessionTime(session), now);
    const list = buckets.get(bucket) ?? [];
    list.push(session);
    buckets.set(bucket, list);
  });
  return order
    .filter((bucket) => buckets.has(bucket))
    .map((bucket) => ({ bucket, sessions: buckets.get(bucket)! }));
};

/** 恢复命令前面加上进入项目目录：macOS/Linux 用 POSIX 的 `cd '...' && ...`；
 *  Windows 的恢复命令是 PowerShell 语法（`&&` 在 Windows PowerShell 5.1 里是语法错误），
 *  改用 `Set-Location '...'` 串接，路径里的单引号按 PowerShell 规则双写。 */
export const buildCdResumeCommand = (projectDir: string, command: string) =>
  isWindows()
    ? `Set-Location '${projectDir.replace(/'/g, "''")}'; ${command}`
    : `cd '${projectDir.replace(/'/g, `'\\''`)}' && ${command}`;

/** 非重叠的小写字符串匹配，位置映射回原文的 UTF-16 偏移。 */
export function* findTextMatches(text: string, query: string) {
  const needle = query.trim().toLowerCase();
  if (!needle) return;
  const haystack = text.toLowerCase();
  let at = haystack.indexOf(needle);
  if (at < 0) return;

  // ASCII 小写长度不变；大段日志不需要逐码点构建偏移数组。
  if (!/[^\x00-\x7f]/.test(text)) {
    while (at >= 0) {
      yield { start: at, end: at + needle.length };
      at = haystack.indexOf(needle, at + needle.length);
    }
    return;
  }

  // 内容必须整串小写以保留词尾 Σ → ς；逐码点小写只用于计算偏移长度。
  // 默认 Unicode 小写的上下文规则不会改变长度，İ → i + ◌̇ 则映射回同一码点。
  const offsets: number[] = [];
  let originalAt = 0;
  for (const point of text) {
    const length = point.toLowerCase().length;
    for (let i = 0; i < length; i += 1) {
      offsets.push(originalAt);
    }
    originalAt += point.length;
  }

  while (at >= 0) {
    const last = offsets[at + needle.length - 1];
    yield {
      start: offsets[at],
      end: last + (text.codePointAt(last)! > 0xffff ? 2 : 1),
    };
    at = haystack.indexOf(needle, at + needle.length);
  }
}

/** 只渲染纯文本和已验证的原文范围，不重新匹配截断后的上下文。 */
export const highlightTextRanges = (
  text: string,
  ranges: readonly SessionTextRange[],
): ReactNode => {
  if (!Array.isArray(ranges)) return text;
  const valid = ranges
    .filter(
      (range) =>
        range &&
        Number.isInteger(range.start) &&
        Number.isInteger(range.end) &&
        range.start >= 0 &&
        range.start < range.end &&
        range.end <= text.length &&
        !(range.start > 0 && text.codePointAt(range.start - 1)! > 0xffff) &&
        !(text.codePointAt(range.end - 1)! > 0xffff),
    )
    .map(({ start, end }) => ({ start, end }))
    .sort((a, b) => a.start - b.start || a.end - b.end);
  const matches: SessionTextRange[] = [];
  for (const match of valid) {
    const previous = matches[matches.length - 1];
    // 小写扩展中的不同匹配可能覆盖同一原文码点；合并，避免重复显示原文。
    if (previous && match.start < previous.end) {
      previous.end = Math.max(previous.end, match.end);
    } else {
      matches.push(match);
    }
  }
  if (!matches.length) return text;

  const parts: ReactNode[] = [];
  let cursor = 0;
  for (const { start, end } of matches) {
    parts.push(
      text.slice(cursor, start),
      createElement(
        "mark",
        {
          key: start,
          className: "rounded-sm bg-warning-soft px-0.5 text-inherit",
        },
        text.slice(start, end),
      ),
    );
    cursor = end;
  }
  parts.push(text.slice(cursor));
  return parts;
};

export const highlightText = (text: string, query: string): ReactNode =>
  highlightTextRanges(text, [...findTextMatches(text, query)]);

/** 截取并压缩空白，把完整原文的命中范围映射到最终摘录的 UTF-16 坐标。 */
export const createHighlightedSnippet = (
  text: string,
  matches: readonly SessionTextRange[],
  start = 0,
  end = text.length,
): { text: string; highlights: SessionTextRange[] } => {
  const source = text.slice(start, end);
  const starts: number[] = [];
  const ends: number[] = [];
  let snippet = start > 0 ? "…" : "";
  for (const part of source.matchAll(/\s+|\S+/g)) {
    const value = part[0];
    const whitespace = /^\s/.test(value);
    const offset = snippet.length;
    snippet += whitespace ? " " : value;
    for (let i = 0; i < value.length; i += 1) {
      starts[part.index + i] = offset + (whitespace ? 0 : i);
      ends[part.index + i] = offset + (whitespace ? 1 : i + 1);
    }
  }
  const highlights = matches.flatMap((match) => {
    const left = Math.max(start, match.start);
    const right = Math.min(end, match.end);
    return left < right
      ? [{ start: starts[left - start], end: ends[right - start - 1] }]
      : [];
  });
  return {
    text: snippet + (end < text.length ? "…" : ""),
    highlights,
  };
};

export const countMatches = (text: string, query: string) => {
  const needle = query.trim().toLowerCase();
  if (!needle) return 0;
  const haystack = text.toLowerCase();
  let count = 0;
  let at = haystack.indexOf(needle);
  while (at >= 0) {
    count += 1;
    at = haystack.indexOf(needle, at + needle.length);
  }
  return count;
};

export type SessionResumeAppearance = "resume" | "return" | "returnToCodeG";

export function getSessionResumeI18nKeys(
  appearance: SessionResumeAppearance | undefined,
): { labelKey: string; tooltipKey: string } {
  if (appearance === "return") {
    return {
      labelKey: "sessionManager.returnToSession",
      tooltipKey: "sessionManager.returnToSessionTooltip",
    };
  }
  if (appearance === "returnToCodeG") {
    return {
      labelKey: "sessionManager.returnToCodeG",
      tooltipKey: "sessionManager.returnToCodeGTooltip",
    };
  }
  return {
    labelKey: "sessionManager.resume",
    tooltipKey: "sessionManager.resumeTooltip",
  };
}
