import { isCursorCapabilitySupported } from "@/config/cursorCapabilities";
import type { SessionMeta } from "@/types";

export const MS_PER_DAY = 86_400_000;
export const STALE_CLEANUP_MIN_DAYS = 1;
export const STALE_CLEANUP_MAX_DAYS = 3650;
export const STALE_CLEANUP_DEFAULT_DAYS = 30;

const CURSOR_AGENT_CHAT_ID =
  /^[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}$/;

function isCursorAgentChatId(sessionId: string): boolean {
  return CURSOR_AGENT_CHAT_ID.test(sessionId);
}

export function sessionMessageSourcePath(
  session: SessionMeta | null | undefined,
): string | undefined {
  if (!session?.sourcePath) {
    return undefined;
  }
  if (session.providerId === "cursor") {
    const fileName = session.sourcePath.split(/[/\\]/).pop();
    return fileName === "store.db" ? session.sourcePath : undefined;
  }
  return session.sourcePath;
}

/** These providers must delete sessions together with their native runtime state. */
export function nativeSessionDeleteHint(session: SessionMeta) {
  switch (session.providerId) {
    case "agy": {
      // Exported CLI transcripts and archived Desktop transcripts have verified deletion paths
      // (CLI index cleanup and Desktop ConversationService/DeleteConversation).
      // Unarchived Desktop conversations remain active on Antigravity's sidebar and stay protected.
      const normalized = session.sourcePath?.replace(/\\/g, "/");
      const match = normalized?.match(
        /\/(antigravity-cli|antigravity)\/brain\/([^/]+)\/\.system_generated\/logs\/transcript_full\.jsonl$/,
      );
      if (!match || match[2] !== session.sessionId) {
        return "sessionManager.agyDeleteHint";
      }
      if (match[1] === "antigravity" && session.archived !== true) {
        return "sessionManager.agyUnarchivedDeleteHint";
      }
      return undefined;
    }
    case "mcode":
      return "sessionManager.mcodeDeleteHint";
    case "dsh":
      return "dsh.deleteSessionHint";
    case "copilot":
      return "sessionManager.copilotDeleteHint";
    case "workbuddy": {
      const normalized = session.sourcePath?.replace(/\\/g, "/");
      const match = normalized?.match(/\/projects\/[^/]+\/([^/]+)\.jsonl$/);
      if (!match || match[1] !== session.sessionId) {
        return "workbuddy.deleteSessionHint";
      }
      if (session.archived !== true) {
        return "sessionManager.workbuddyUnarchivedDeleteHint";
      }
      return undefined;
    }
    case "codebuddy": {
      const normalized = session.sourcePath?.replace(/\\/g, "/");
      if (!normalized || !/\/projects\/[^/]+\/[^/]+\.jsonl$/.test(normalized)) {
        return "sessionManager.codebuddyDeleteHint";
      }
      return undefined;
    }
    case "zcode":
      return "sessionManager.zcodeDeleteHint";
    case "qoder":
      return "qoder.deleteSessionHint";
    case "openclaw":
      return session.sourcePath?.startsWith("openclaw-sqlite:")
        ? "sessionManager.openclawDeleteHint"
        : undefined;
  }
}

export function isSessionDeletable(session: SessionMeta): boolean {
  if (!session.sourcePath || nativeSessionDeleteHint(session)) {
    return false;
  }
  if (session.providerId === "cursor") {
    return (
      isCursorCapabilitySupported("sessionDeletion") &&
      isCursorAgentChatId(session.sessionId)
    );
  }
  return true;
}

export function isSessionBulkDeletable(session: SessionMeta): boolean {
  return isSessionDeletable(session);
}

export function normalizeStaleCleanupDays(days: number): number | null {
  if (
    !Number.isInteger(days) ||
    days < STALE_CLEANUP_MIN_DAYS ||
    days > STALE_CLEANUP_MAX_DAYS
  ) {
    return null;
  }
  return days;
}

export function getSessionActivityAt(session: SessionMeta): number | undefined {
  return session.lastActiveAt || session.createdAt || undefined;
}

export type SessionCleanupMode = "stale" | "inactive";

export function getSessionLiveKey(
  session: Pick<SessionMeta, "providerId" | "sessionId">,
): string {
  return `${session.providerId}:${session.sessionId}`;
}

export function sessionLiveProbeSourcePath(
  session: SessionMeta,
): string | undefined {
  return sessionMessageSourcePath(session) ?? session.sourcePath ?? undefined;
}

export function summarizeCleanupCandidates(
  sessions: SessionMeta[],
  mode: SessionCleanupMode,
  days: number,
  now = Date.now(),
): { candidates: SessionMeta[]; skippedNotDeletable: number } {
  if (mode === "inactive") {
    const candidates: SessionMeta[] = [];
    let skippedNotDeletable = 0;
    for (const session of sessions) {
      if (isSessionBulkDeletable(session)) {
        candidates.push(session);
      } else {
        skippedNotDeletable += 1;
      }
    }
    return { candidates, skippedNotDeletable };
  }

  const { targets, skipped } = summarizeStaleCleanup(sessions, days, now);
  return { candidates: targets, skippedNotDeletable: skipped };
}

export function excludeLiveSessions(
  candidates: SessionMeta[],
  liveKeys: ReadonlySet<string>,
): { targets: SessionMeta[]; skippedLive: number } {
  const targets: SessionMeta[] = [];
  let skippedLive = 0;

  for (const session of candidates) {
    if (liveKeys.has(getSessionLiveKey(session))) {
      skippedLive += 1;
    } else {
      targets.push(session);
    }
  }

  return { targets, skippedLive };
}

export function summarizeStaleCleanup(
  sessions: SessionMeta[],
  days: number,
  now = Date.now(),
): { targets: SessionMeta[]; skipped: number } {
  const normalized = normalizeStaleCleanupDays(days);
  if (normalized === null) {
    return { targets: [], skipped: 0 };
  }

  const cutoff = now - normalized * MS_PER_DAY;
  const targets: SessionMeta[] = [];
  let skipped = 0;

  for (const session of sessions) {
    const activityAt = getSessionActivityAt(session);
    if (!activityAt || activityAt > cutoff) {
      continue;
    }
    if (isSessionBulkDeletable(session)) {
      targets.push(session);
    } else {
      skipped += 1;
    }
  }

  return { targets, skipped };
}
