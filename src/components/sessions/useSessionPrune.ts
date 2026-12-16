import { useEffect, useState } from "react";
import { useQueryClient } from "@tanstack/react-query";
import { sessionsApi } from "@/lib/api";
import type { WtsRegisteredWorktreeAssessment } from "@/lib/api/sessions";
import type { SessionMeta } from "@/types";
import { sessionKeys } from "@/lib/query/sessions";
import { getSessionKey } from "./utils";
import { extractErrorMessage } from "@/utils/errorUtils";
import {
  STALE_CLEANUP_DEFAULT_DAYS,
  normalizeStaleCleanupDays,
} from "./sessionCapabilities";

export const SESSION_STALE_CLEANUP_DAYS_STORAGE_KEY =
  "cc-switch.sessionManager.staleCleanupDays";

const readStaleCleanupDays = (): number => {
  try {
    const stored = Number(
      window.localStorage.getItem(SESSION_STALE_CLEANUP_DAYS_STORAGE_KEY),
    );
    return normalizeStaleCleanupDays(stored) ?? STALE_CLEANUP_DEFAULT_DAYS;
  } catch {
    return STALE_CLEANUP_DEFAULT_DAYS;
  }
};

/**
 * Stale-session / WTS / empty-bucket prune dialogs and prune API.
 * Kept out of SessionManagerPage so upstream reader-shell edits collide less.
 */
export function useSessionPrune() {
  const queryClient = useQueryClient();
  const [staleCleanupOpen, setStaleCleanupOpen] = useState(false);
  const [staleCleanupDays, setStaleCleanupDays] =
    useState(readStaleCleanupDays);

  useEffect(() => {
    try {
      window.localStorage.setItem(
        SESSION_STALE_CLEANUP_DAYS_STORAGE_KEY,
        String(staleCleanupDays),
      );
    } catch {
      // ignore
    }
  }, [staleCleanupDays]);

  const execute = async (
    targets: SessionMeta[],
    directories: WtsRegisteredWorktreeAssessment[],
    branches: boolean,
    storage: boolean,
    onProgress: (done: number) => void,
    onDeleted: (keys: Set<string>) => void,
  ) => {
    const result = {
      sessions: 0,
      removed: 0,
      branchesRemoved: 0,
      storage: 0,
      errors: [] as string[],
    };
    try {
      if (targets.length) {
        const items = await sessionsApi.deleteMany(
          targets.map(({ providerId, sessionId, sourcePath }) => ({
            providerId,
            sessionId,
            sourcePath: sourcePath!,
          })),
        );
        const deleted = new Set<string>();
        for (const item of items) {
          if (!item.success) {
            result.errors.push(item.error || item.sessionId);
            continue;
          }
          deleted.add(getSessionKey(item));
          queryClient.removeQueries({
            queryKey: sessionKeys.messages(item.providerId, item.sourcePath),
          });
          queryClient.removeQueries({
            queryKey: sessionKeys.transcript(item.providerId, item.sourcePath),
          });
        }
        result.sessions = deleted.size;
        onDeleted(deleted);
      }
      if (directories.length) {
        const batch = await sessionsApi.removeStaleRegisteredWtsWorktrees(
          directories,
          branches,
          onProgress,
        );
        result.removed = batch.removed;
        result.branchesRemoved = batch.branchesRemoved;
        result.errors.push(
          ...batch.failed.map((f) => `${f.path} · ${f.error}`),
        );
      }
      if (storage) {
        const r = await sessionsApi.pruneSessionStorage();
        result.storage =
          r.cursor.bucketsRemoved +
          r.cursor.staleChatsRemoved +
          r.cursor.orphanDirsRemoved +
          r.claudePartitionsRemoved +
          r.codexEmptyDirsRemoved +
          r.geminiPartitionsRemoved +
          r.grokPartitionsRemoved +
          r.cursorDesktopWorkspacesRemoved +
          (r.codeg?.conversationsRemoved ?? 0) +
          (r.codeg?.foldersRemoved ?? 0);
      }
    } catch (error) {
      result.errors.push(extractErrorMessage(error) || String(error));
    }
    await queryClient.invalidateQueries({ queryKey: ["sessions"] });
    return result;
  };
  return {
    staleCleanupOpen,
    setStaleCleanupOpen,
    staleCleanupDays,
    setStaleCleanupDays,
    openStaleCleanup: () => setStaleCleanupOpen(true),
    execute,
  };
}
