import {
  forwardRef,
  useCallback,
  useEffect,
  useImperativeHandle,
  useState,
} from "react";
import { useTranslation } from "react-i18next";
import { Combine, Plus } from "lucide-react";
import { toast } from "@/lib/toast";
import { Button } from "@/components/ui/button";
import { ConfirmDialog } from "@/components/ConfirmDialog";
import { UniversalProviderCard } from "./UniversalProviderCard";
import { UniversalProviderFormModal } from "./UniversalProviderFormModal";
import { universalProvidersApi } from "@/lib/api";
import type { UniversalProvider, UniversalProvidersMap } from "@/types";
import { deepClone } from "@/utils/deepClone";

export type UniversalProviderPanelHandle = {
  openCreate: () => void;
};

type UniversalProviderPanelProps = {
  /** `page`：侧栏全局页（标题由 AppPageHeader 承担）；`embedded`：管理全屏内嵌 */
  variant?: "embedded" | "page";
};

export const UniversalProviderPanel = forwardRef<
  UniversalProviderPanelHandle,
  UniversalProviderPanelProps
>(function UniversalProviderPanel({ variant = "embedded" }, ref) {
  const { t } = useTranslation();

  const [providers, setProviders] = useState<UniversalProvidersMap>({});
  const [loading, setLoading] = useState(true);
  const [isFormOpen, setIsFormOpen] = useState(false);
  const [editingProvider, setEditingProvider] =
    useState<UniversalProvider | null>(null);
  const [deleteConfirm, setDeleteConfirm] = useState<{
    open: boolean;
    id: string;
    name: string;
  }>({ open: false, id: "", name: "" });
  const [syncConfirm, setSyncConfirm] = useState<{
    open: boolean;
    id: string;
    name: string;
  }>({ open: false, id: "", name: "" });

  const openCreate = useCallback(() => {
    setEditingProvider(null);
    setIsFormOpen(true);
  }, []);

  useImperativeHandle(ref, () => ({ openCreate }), [openCreate]);

  const loadProviders = useCallback(async () => {
    try {
      setLoading(true);
      const data = await universalProvidersApi.getAll();
      setProviders(data);
    } catch (error) {
      console.error("Failed to load universal providers:", error);
      toast.error(
        t("universalProvider.loadError", {
          defaultValue: "加载统一供应商失败",
        }),
      );
    } finally {
      setLoading(false);
    }
  }, [t]);

  useEffect(() => {
    loadProviders();
  }, [loadProviders]);

  // 添加/编辑供应商（弹窗提交后自己会关，编辑状态由 onClose 清）
  const handleSave = useCallback(
    async (provider: UniversalProvider) => {
      try {
        await universalProvidersApi.upsert(provider);

        if (!editingProvider) {
          try {
            await universalProvidersApi.sync(provider.id);
          } catch (error) {
            // 已经存进去了：同步失败只提示，并刷新列表，免得用户以为没加成功再加一次
            console.error("Added universal provider but sync failed:", error);
            toast.warning(
              t("universalProvider.addedButSyncFailed", {
                defaultValue: "统一供应商已添加，但同步失败",
              }),
            );
            loadProviders();
            return;
          }
        }

        toast.success(
          editingProvider
            ? t("universalProvider.updated", {
                defaultValue: "统一供应商已更新",
              })
            : t("universalProvider.addedAndSynced", {
                defaultValue: "统一供应商已添加、同步并设为当前",
              }),
        );
        loadProviders();
      } catch (error) {
        console.error("Failed to save universal provider:", error);
        toast.error(
          t("universalProvider.saveError", {
            defaultValue: "保存统一供应商失败",
          }),
        );
      }
    },
    [editingProvider, loadProviders, t],
  );

  // 保存并同步供应商（编辑弹窗提交后自己会关，编辑状态由 onClose 清）
  const handleSaveAndSync = useCallback(
    async (provider: UniversalProvider) => {
      try {
        await universalProvidersApi.upsert(provider);
      } catch (error) {
        console.error("Failed to save universal provider:", error);
        toast.error(
          t("universalProvider.saveError", {
            defaultValue: "保存统一供应商失败",
          }),
        );
        return;
      }

      // 改动已经存进去了：同步失败也要刷新列表，否则再编辑时表单还是旧值，一保存就盖回去
      try {
        await universalProvidersApi.sync(provider.id);
        toast.success(
          t("universalProvider.savedAndSynced", {
            defaultValue: "已保存、同步并设为各勾选应用的当前供应商",
          }),
        );
      } catch (error) {
        console.error("Saved universal provider but sync failed:", error);
        toast.warning(
          t("universalProvider.savedButSyncFailed", {
            defaultValue: "统一供应商已保存，但同步失败",
          }),
        );
      }
      loadProviders();
    },
    [loadProviders, t],
  );

  const handleDelete = useCallback(async () => {
    if (!deleteConfirm.id) return;

    try {
      await universalProvidersApi.delete(deleteConfirm.id);
      toast.success(
        t("universalProvider.deleted", { defaultValue: "统一供应商已删除" }),
      );
      loadProviders();
    } catch (error) {
      console.error("Failed to delete universal provider:", error);
      toast.error(
        t("universalProvider.deleteError", {
          defaultValue: "删除统一供应商失败",
        }),
      );
    } finally {
      setDeleteConfirm({ open: false, id: "", name: "" });
    }
  }, [deleteConfirm.id, loadProviders, t]);

  const handleSync = useCallback(async () => {
    if (!syncConfirm.id) return;

    try {
      await universalProvidersApi.sync(syncConfirm.id);
      toast.success(
        t("universalProvider.synced", {
          defaultValue: "已同步并设为各勾选应用的当前供应商",
        }),
      );
    } catch (error) {
      console.error("Failed to sync universal provider:", error);
      toast.error(
        t("universalProvider.syncError", {
          defaultValue: "同步统一供应商失败",
        }),
      );
    } finally {
      setSyncConfirm({ open: false, id: "", name: "" });
    }
  }, [syncConfirm.id, t]);

  const handleSyncClick = useCallback(
    (id: string) => {
      const provider = providers[id];
      setSyncConfirm({
        open: true,
        id,
        name: provider?.name || id,
      });
    },
    [providers],
  );

  const handleDuplicate = useCallback(
    async (provider: UniversalProvider) => {
      const duplicated: UniversalProvider = {
        ...deepClone(provider),
        id: crypto.randomUUID(),
        name: `${provider.name} copy`,
        createdAt: Date.now(),
      };
      try {
        await universalProvidersApi.upsert(duplicated);
      } catch (error) {
        console.error("Failed to duplicate universal provider:", error);
        toast.error(
          t("universalProvider.duplicateError", {
            defaultValue: "复制统一供应商失败",
          }),
        );
        return;
      }

      // 副本已经存进去了：同步失败只提示，并刷新列表，免得用户以为没复制成功再点一次
      try {
        await universalProvidersApi.sync(duplicated.id);
        toast.success(
          t("universalProvider.duplicatedAndSynced", {
            defaultValue: "统一供应商已复制、同步并设为当前",
          }),
        );
      } catch (error) {
        console.error("Duplicated universal provider but sync failed:", error);
        toast.warning(
          t("universalProvider.duplicatedButSyncFailed", {
            defaultValue: "统一供应商已复制，但同步失败",
          }),
        );
      }
      loadProviders();
    },
    [loadProviders, t],
  );

  const handleEdit = useCallback((provider: UniversalProvider) => {
    setEditingProvider(provider);
    setIsFormOpen(true);
  }, []);

  const handleDeleteClick = useCallback(
    (id: string) => {
      const provider = providers[id];
      setDeleteConfirm({
        open: true,
        id,
        name: provider?.name || id,
      });
    },
    [providers],
  );

  const providerList = Object.values(providers);
  const addLabel = t("universalProvider.add", {
    defaultValue: "添加统一供应商",
  });

  return (
    <div className="space-y-4">
      {variant === "embedded" ? (
        <div className="flex items-center gap-2">
          <Combine className="h-5 w-5 text-primary" />
          <h2 className="text-lg font-semibold">
            {t("universalProvider.title", { defaultValue: "统一供应商" })}
          </h2>
          <span className="rounded-full bg-subtle px-2 py-0.5 text-xs text-fg-2">
            {providerList.length}
          </span>
          <div className="ms-auto">
            <Button variant="quiet" size="regular" onClick={openCreate}>
              <Plus className="h-4 w-4" />
              {addLabel}
            </Button>
          </div>
        </div>
      ) : null}

      <p className="text-sm text-fg-2">
        {t("universalProvider.description", {
          defaultValue:
            "一处配置，同步到 Claude、Codex、Gemini：保存后会写入各应用并设为当前。",
        })}
      </p>

      {loading ? (
        <div className="flex items-center justify-center py-12">
          <div className="h-6 w-6 animate-spin rounded-full border-2 border-primary border-t-transparent" />
        </div>
      ) : providerList.length === 0 ? (
        <div className="flex flex-col items-center justify-center rounded-xl border border-dashed py-12 text-center">
          <Combine className="mb-3 h-10 w-10 text-fg-3" />
          <p className="text-sm text-fg-2">
            {t("universalProvider.empty", {
              defaultValue: "还没有统一供应商",
            })}
          </p>
          <p className="mt-1 text-xs text-fg-3">
            {t("universalProvider.emptyHint", {
              defaultValue: "点击下方「添加统一供应商」按钮创建一个",
            })}
          </p>
          <Button
            className="mt-4"
            variant="quiet"
            size="regular"
            onClick={openCreate}
          >
            <Plus className="h-4 w-4" />
            {addLabel}
          </Button>
        </div>
      ) : (
        <div className="grid gap-4 sm:grid-cols-2 lg:grid-cols-3">
          {providerList.map((provider) => (
            <UniversalProviderCard
              key={provider.id}
              provider={provider}
              onEdit={handleEdit}
              onDelete={handleDeleteClick}
              onSync={handleSyncClick}
              onDuplicate={handleDuplicate}
            />
          ))}
        </div>
      )}

      {/* 添加入口：表单里可以选 NewAPI 或自定义网关 */}
      {!loading && (
        <div className="flex justify-center">
          <Button onClick={() => setIsFormOpen(true)}>
            <Plus className="h-4 w-4" />
            {t("universalProvider.add", { defaultValue: "添加统一供应商" })}
          </Button>
        </div>
      )}

      {/* 表单模态框 */}
      <UniversalProviderFormModal
        isOpen={isFormOpen}
        onClose={() => {
          setIsFormOpen(false);
          setEditingProvider(null);
        }}
        onSave={handleSave}
        onSaveAndSync={handleSaveAndSync}
        editingProvider={editingProvider}
      />

      <ConfirmDialog
        isOpen={deleteConfirm.open}
        title={t("universalProvider.deleteConfirmTitle", {
          defaultValue: "删除统一供应商",
        })}
        message={t("universalProvider.deleteConfirmDescription", {
          defaultValue: `确定要删除 "${deleteConfirm.name}" 吗？这将同时删除它在各应用中生成的供应商配置。`,
          name: deleteConfirm.name,
        })}
        confirmText={t("common.delete", { defaultValue: "删除" })}
        onConfirm={handleDelete}
        onCancel={() => setDeleteConfirm({ open: false, id: "", name: "" })}
      />

      <ConfirmDialog
        isOpen={syncConfirm.open}
        title={t("universalProvider.syncConfirmTitle", {
          defaultValue: "同步统一供应商",
        })}
        message={t("universalProvider.syncConfirmDescription", {
          defaultValue: `同步 "${syncConfirm.name}" 会更新勾选应用中的关联供应商，并设为各应用的当前供应商。确定要继续吗？`,
          name: syncConfirm.name,
        })}
        confirmText={t("universalProvider.syncConfirm", {
          defaultValue: "同步",
        })}
        onConfirm={handleSync}
        onCancel={() => setSyncConfirm({ open: false, id: "", name: "" })}
      />
    </div>
  );
});
