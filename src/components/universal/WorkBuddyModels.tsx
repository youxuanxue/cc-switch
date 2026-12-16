import { useEffect, useState, useRef } from "react";
import { useTranslation } from "react-i18next";
import { toast } from "sonner";
import {
  fetchModelsForConfig,
  showFetchModelsError,
  type FetchedModel,
} from "@/lib/api/model-fetch";
import {
  ClaudeStackModelsField,
  type ClaudeStackModelRow,
} from "@/components/providers/forms/ClaudeStackModelsField";
export function validWorkBuddyUrl(value: string) {
  try {
    const url = new URL(value);
    const local =
      ["localhost", "[::1]"].includes(url.hostname) ||
      /^127\.\d+\.\d+\.\d+$/.test(url.hostname);
    return (
      !url.username &&
      !url.password &&
      !url.search &&
      !url.hash &&
      (url.protocol === "https:" || (local && url.protocol === "http:"))
    );
  } catch {
    return false;
  }
}

export function WorkBuddyModels({
  baseUrl,
  apiKey,
  rows,
  onRowsChange,
}: {
  baseUrl: string;
  apiKey: string;
  rows: ClaudeStackModelRow[];
  onRowsChange: (rows: ClaudeStackModelRow[]) => void;
}) {
  const { t } = useTranslation();
  const [models, setModels] = useState<FetchedModel[]>([]);
  const [busy, setBusy] = useState(false);
  const generation = useRef(0);
  useEffect(() => {
    generation.current++;
    setBusy(false);
    setModels([]);
  }, [baseUrl, apiKey]);
  async function fetchModels() {
    if (!baseUrl.trim() || !apiKey.trim()) {
      showFetchModelsError(null, t, {
        hasBaseUrl: !!baseUrl.trim(),
        hasApiKey: !!apiKey.trim(),
      });
      return;
    }
    if (!validWorkBuddyUrl(baseUrl)) {
      toast.error(t("universalProvider.workbuddyUrl"));
      return;
    }
    const request = ++generation.current;
    setBusy(true);
    try {
      const result = await fetchModelsForConfig(baseUrl.trim(), apiKey.trim());
      if (request !== generation.current) return;
      setModels(result);
      if (!result.length) toast.info(t("providerForm.fetchModelsEmpty"));
    } catch (error) {
      if (request === generation.current) showFetchModelsError(error, t);
    } finally {
      if (request === generation.current) setBusy(false);
    }
  }
  return (
    <>
      <p className="text-sm text-fg-2">
        {t("universalProvider.workbuddyReplace")}
      </p>
      {baseUrl && !validWorkBuddyUrl(baseUrl) && (
        <p role="alert">{t("universalProvider.workbuddyUrl")}</p>
      )}
      <ClaudeStackModelsField
        workbuddy
        rows={rows}
        onRowsChange={onRowsChange}
        fetchedModels={models}
        onFetchModels={fetchModels}
        isFetchingModels={busy}
        baseUrl={baseUrl}
      />
    </>
  );
}
