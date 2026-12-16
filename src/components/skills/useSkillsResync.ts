import { useCallback } from "react";
import { useTranslation } from "react-i18next";
import { toast } from "@/lib/toast";
import { skillsCoreApi, skillsCoreAgentLabel } from "@/lib/api/skillsCore";

/** Core sync is one transaction, not a loop over legacy per-app switches. */
export function useSkillsResync() {
  const { t } = useTranslation();
  return useCallback(async () => {
    const result = await skillsCoreApi.sync(false);
    const failed = result.projections.filter(
      (projection) => !projection.aligned,
    );
    if (failed.length) {
      toast.warning(
        t("skills.storageSheet.resyncPartial", {
          count: failed.length,
          apps: failed
            .map(({ agent }) => skillsCoreAgentLabel(agent))
            .join(t("mcpPage.listSeparator")),
        }),
        { description: result.broken.join("\n"), closeButton: true },
      );
    } else if (result.broken.length) {
      toast.warning(t("skills.core.broken"), {
        description: result.broken.join("\n"),
        closeButton: true,
      });
    } else {
      toast.success(t("skills.storageSheet.resyncDone"), { closeButton: true });
    }
    return result;
  }, [t]);
}
