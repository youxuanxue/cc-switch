import {
  useState,
  useMemo,
  useRef,
  useEffect,
  forwardRef,
  useImperativeHandle,
} from "react";
import { useTranslation } from "react-i18next";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";
import {
  RefreshCw,
  Search,
  Loader2,
  Settings,
  type LucideIcon,
} from "lucide-react";
import { toast } from "@/lib/toast";
import { Notice } from "@/components/ui/notice";
import { formatSkillError } from "@/lib/errors/skillErrorParser";
import { describeRepoFailures } from "./repoFailures";
import { GITHUB_HOST } from "./repoUrl";
import { SkillCard } from "./SkillCard";
import { RepoManagerPanel } from "./RepoManagerPanel";
import {
  useDiscoverableSkills,
  useDiscoverableSkillsFailures,
  useRefreshDiscoverableSkills,
  useSkillRepoTokens,
  useSkillRepoTokenActions,
  useInstalledSkills,
  useSkillRepos,
  useAddSkillRepo,
  useRemoveSkillRepo,
  useSearchSkillsSh,
} from "@/hooks/useSkills";
import type { AppId } from "@/lib/api/types";
import type {
  DiscoverableSkill,
  SkillRepo,
  SkillsShDiscoverableSkill,
} from "@/lib/api/skills";

export type SkillsPageSource = "repos" | "skillssh";

interface SkillsPageProps {
  initialApp?: AppId;
  onSourceChange?: (source: SkillsPageSource) => void;
}

export interface SkillsPageHandle {
  refresh: () => void;
  openRepoManager: () => void;
}

type SkillsPageHeaderAction = {
  key: string;
  sources: readonly SkillsPageSource[];
  labelKey: string;
  Icon: LucideIcon;
  execute: (page: SkillsPageHandle | null) => void;
};

const SKILLS_PAGE_HEADER_ACTIONS: readonly SkillsPageHeaderAction[] = [
  {
    key: "refresh-repos",
    sources: ["repos"],
    labelKey: "skills.refresh",
    Icon: RefreshCw,
    execute: (page) => page?.refresh(),
  },
  {
    key: "manage-repos",
    sources: ["repos", "skillssh"],
    labelKey: "skills.repoManager",
    Icon: Settings,
    execute: (page) => page?.openRepoManager(),
  },
];

export const getSkillsPageHeaderActions = (source: SkillsPageSource) =>
  SKILLS_PAGE_HEADER_ACTIONS.filter((action) =>
    action.sources.includes(source),
  );

const SKILLSSH_PAGE_SIZE = 20;

function repoLabel(skill: DiscoverableSkill) {
  const host =
    skill.repoHost && skill.repoHost !== GITHUB_HOST
      ? `${skill.repoHost}/`
      : "";
  return `${host}${skill.repoOwner}/${skill.repoName}`;
}

function RepoManager({
  onClose,
  ...props
}: Omit<React.ComponentProps<typeof RepoManagerPanel>, "tokens">) {
  const { data: repoTokens } = useSkillRepoTokens();
  const { setToken, deleteToken } = useSkillRepoTokenActions();
  return (
    <RepoManagerPanel
      {...props}
      onClose={onClose}
      tokens={{
        hosts: repoTokens?.hosts ?? [],
        secureStorage: repoTokens?.secureStorage ?? true,
        onSave: setToken,
        onRemove: deleteToken,
      }}
    />
  );
}

/**
 * Skills 发现面板
 * 用于浏览和安装来自仓库或 skills.sh 的 Skills
 */
export const SkillsPage = forwardRef<SkillsPageHandle, SkillsPageProps>(
  ({ initialApp: _initialApp = "claude", onSourceChange }, ref) => {
    const { t } = useTranslation();
    const [repoManagerOpen, setRepoManagerOpen] = useState(false);
    const [searchQuery, setSearchQuery] = useState("");
    const [filterRepo, setFilterRepo] = useState<string>("all");
    const [filterStatus, setFilterStatus] = useState<
      "all" | "installed" | "uninstalled"
    >("all");

    // skills.sh 搜索状态
    const [searchSource, setSearchSource] = useState<SkillsPageSource>();
    const [skillsShInput, setSkillsShInput] = useState("");
    const [skillsShQuery, setSkillsShQuery] = useState("");
    const [skillsShOffset, setSkillsShOffset] = useState(0);
    const [skillsShPages, setSkillsShPages] = useState<
      Map<number, SkillsShDiscoverableSkill[]>
    >(new Map());
    const {
      data: discoverableSkills = [],
      isLoading: loadingDiscoverable,
      isFetching: fetchingDiscoverable,
      isError: discoverError,
      error: discoverErrorValue,
    } = useDiscoverableSkills();
    const refreshDiscoverable = useRefreshDiscoverableSkills();
    const { data: repoFailures = [] } = useDiscoverableSkillsFailures();
    const { data: installedSkills = [] } = useInstalledSkills();
    const {
      data: repos = [],
      refetch: refetchRepos,
      isLoading: loadingRepos,
      error: reposError,
    } = useSkillRepos();
    const {
      data: skillsShResult,
      isLoading: loadingSkillsSh,
      isFetching: fetchingSkillsSh,
      isPlaceholderData: placeholderSkillsSh,
      isError: skillsShError,
      dataUpdatedAt: skillsShUpdatedAt,
      refetch: refetchSkillsSh,
    } = useSearchSkillsSh(skillsShQuery, SKILLSSH_PAGE_SIZE, skillsShOffset);
    // 按 offset 存每一页：同一页后台重拉（窗口聚焦/重连）时原地替换，不重复追加；
    // 带上 skillsShUpdatedAt 确保返回相同数据时也同步更新。
    useEffect(() => {
      if (skillsShResult && !placeholderSkillsSh) {
        setSkillsShPages((prev) => {
          const next = skillsShOffset === 0 ? new Map() : new Map(prev);
          next.set(skillsShOffset, skillsShResult.skills);
          return next;
        });
      }
    }, [
      skillsShResult,
      skillsShOffset,
      placeholderSkillsSh,
      skillsShUpdatedAt,
    ]);

    const accumulatedResults = useMemo(() => {
      const seen = new Set<string>();
      const merged: SkillsShDiscoverableSkill[] = [];
      const offsets = [...skillsShPages.keys()].sort((a, b) => a - b);
      for (const offset of offsets) {
        for (const item of skillsShPages.get(offset) ?? []) {
          if (seen.has(item.key)) continue;
          seen.add(item.key);
          merged.push(item);
        }
      }
      return merged;
    }, [skillsShPages]);

    const refetchPageZeroRef = useRef(false);

    useEffect(() => {
      if (skillsShOffset === 0 && refetchPageZeroRef.current) {
        refetchPageZeroRef.current = false;
        void refetchSkillsSh();
      }
    }, [skillsShOffset, refetchSkillsSh]);

    // 页头刷新：不先清空已展示的列表；翻过页时回到第一页并强制重拉（不吃 5 分钟缓存）
    const refreshSkillsSh = () => {
      if (skillsShQuery.length < 2) return;
      if (skillsShOffset === 0) {
        void refetchSkillsSh();
      } else {
        refetchPageZeroRef.current = true;
        setSkillsShOffset(0);
      }
    };

    const handleSkillsShSearch = () => {
      const trimmed = skillsShInput.trim();
      if (trimmed.length < 2 || fetchingSkillsSh) return;
      if (trimmed === skillsShQuery) return refreshSkillsSh();
      setSkillsShOffset(0);
      setSkillsShPages(new Map());
      setSkillsShQuery(trimmed);
    };

    // The repository table is keyed by owner/name. An installation also belongs
    // to a host: switching forge cannot silently adopt the previous installation.
    const byDir = useMemo(
      () =>
        new Map(
          installedSkills.map((skill) => [
            skill.directory.toLowerCase(),
            skill,
          ]),
        ),
      [installedSkills],
    );
    const withStatus = (skill: DiscoverableSkill) => {
      const dir = skill.directory.split(/[/\\]/).pop()?.toLowerCase() ?? "";
      const found = byDir.get(dir);
      const installed =
        !!found &&
        (found.repoHost || GITHUB_HOST).toLowerCase() ===
          (skill.repoHost || GITHUB_HOST).toLowerCase() &&
        found.repoOwner?.toLowerCase() === skill.repoOwner.toLowerCase() &&
        found.repoName?.toLowerCase() === skill.repoName.toLowerCase();
      return { ...skill, installed, conflict: installed ? undefined : found };
    };
    const repoOptions = Array.from(
      new Set(discoverableSkills.map(repoLabel)),
    ).sort();
    const groups = new Map<string, number>();
    const groupKey = (skill: DiscoverableSkill) =>
      `${repoLabel(skill)}:${skill.name}`.toLowerCase();
    for (const skill of discoverableSkills) {
      const key = groupKey(skill);
      groups.set(key, (groups.get(key) ?? 0) + 1);
    }
    const skills = discoverableSkills.map((skill) => ({
      ...withStatus(skill),
      showDirectory: (groups.get(groupKey(skill)) ?? 0) > 1,
    }));
    const loading =
      loadingRepos ||
      loadingDiscoverable ||
      (fetchingDiscoverable && !skills.length);
    const queryError = reposError || (discoverError && discoverErrorValue);
    const loadError =
      queryError &&
      formatSkillError(
        queryError instanceof Error ? queryError.message : String(queryError),
        t,
        "skillsPage.discover.loadFailed",
      );
    const effectiveSource =
      searchSource ??
      (!repos.length && !loading && !loadError && !repoFailures.length
        ? "skillssh"
        : "repos");
    const reload = () => {
      void refreshDiscoverable();
      void refetchRepos();
    };
    useImperativeHandle(ref, () => ({
      refresh: effectiveSource === "repos" ? reload : refreshSkillsSh,
      openRepoManager: () => setRepoManagerOpen(true),
    }));
    const handleInstall = async () => {
      toast.info(t("skills.core.installFromCatalogOnly"));
    };
    const addRepoMutation = useAddSkillRepo();
    const removeRepoMutation = useRemoveSkillRepo();

    const addRepo = async (repo: SkillRepo) => {
      const discovery = await addRepoMutation.mutateAsync(repo);
      if (!discovery) {
        toast.warning(t("skillsPage.discover.loadFailed"));
        return;
      }
      // 已入库但没读到（下载失败、不是压缩包…）：别报「识别到 0 个」，把原因说出来（#9812）
      const failures = discovery?.failures ?? [];
      if (failures.length > 0) {
        toast.warning(
          t("skillsPage.repoFail.title", {
            count: failures.length,
            repos: describeRepoFailures(failures, t),
          }),
          { closeButton: true },
        );
        return;
      }
      toast.success(
        t("skills.repo.addSuccess", {
          owner: repo.owner,
          name: repo.name,
          count: discovery?.skills.length ?? 0,
        }),
        { closeButton: true },
      );
    };

    const removeRepo = async (owner: string, name: string) => {
      try {
        await removeRepoMutation.mutateAsync({ owner, name });
        toast.success(t("skills.repo.removeSuccess", { owner, name }), {
          closeButton: true,
        });
      } catch (error) {
        toast.error(t("common.error"), { description: String(error) });
      }
    };

    /** 勾掉 = 停用：add_skill_repo 是 INSERT OR REPLACE，带 enabled=false 写回即可 */
    const setRepoEnabled = async (repo: SkillRepo, enabled: boolean) => {
      try {
        await addRepoMutation.mutateAsync({ ...repo, enabled });
      } catch (error) {
        toast.error(t("common.error"), { description: String(error) });
      }
    };

    const filteredSkills = skills.filter((skill) => {
      if (filterRepo !== "all" && repoLabel(skill) !== filterRepo) return false;
      if (filterStatus === "installed" && !skill.installed) return false;
      if (filterStatus === "uninstalled" && (skill.installed || skill.conflict))
        return false;
      const query = searchQuery.trim().toLowerCase();
      return (
        !query ||
        [skill.name, skill.description, skill.directory, repoLabel(skill)].some(
          (text) => text?.toLowerCase().includes(query),
        )
      );
    });
    const failureMessage = repoFailures.length
      ? t("skillsPage.repoFail.title", {
          count: repoFailures.length,
          repos: describeRepoFailures(repoFailures, t),
        })
      : null;
    const hasMoreSkillsSh =
      skillsShResult && accumulatedResults.length < skillsShResult.totalCount;
    const searchingSkillsSh =
      (loadingSkillsSh || fetchingSkillsSh) && accumulatedResults.length === 0;
    useEffect(() => {
      onSourceChange?.(effectiveSource);
    }, [effectiveSource, onSourceChange]);

    return (
      <div className="px-6 flex flex-col flex-1 min-h-0 overflow-hidden bg-background/50">
        {/* 技能网格（可滚动详情区域） */}
        <div className="flex-1 overflow-y-auto overflow-x-hidden animate-fade-in">
          <div className="py-4">
            {/* 搜索来源切换 + 搜索框 */}
            <div className="mb-6 flex flex-col gap-3 md:flex-row md:items-center">
              {/* 来源切换 */}
              <div className="inline-flex gap-1 rounded-md border border-border-default bg-background p-1 shrink-0">
                <Button
                  type="button"
                  size="sm"
                  variant={effectiveSource === "repos" ? "default" : "ghost"}
                  className={
                    effectiveSource === "repos"
                      ? "shadow-sm min-w-[64px]"
                      : "text-muted-foreground hover:text-foreground hover:bg-muted min-w-[64px]"
                  }
                  onClick={() => setSearchSource("repos")}
                >
                  {t("skills.searchSource.repos")}
                </Button>
                <Button
                  type="button"
                  size="sm"
                  variant={effectiveSource === "skillssh" ? "default" : "ghost"}
                  className={
                    effectiveSource === "skillssh"
                      ? "shadow-sm min-w-[80px]"
                      : "text-muted-foreground hover:text-foreground hover:bg-muted min-w-[80px]"
                  }
                  onClick={() => setSearchSource("skillssh")}
                >
                  skills.sh
                </Button>
              </div>

              {effectiveSource === "repos" ? (
                <>
                  {/* 仓库模式搜索框 */}
                  <div className="relative flex-1 min-w-0">
                    <Search className="absolute left-3 top-1/2 -translate-y-1/2 h-4 w-4 text-muted-foreground" />
                    <Input
                      type="text"
                      aria-label={t("skillsPage.discover.searchAria")}
                      placeholder={t("skills.searchPlaceholder")}
                      value={searchQuery}
                      onChange={(e) => setSearchQuery(e.target.value)}
                      className="pl-9 pr-3"
                    />
                  </div>
                  {/* 仓库筛选 */}
                  <div className="w-full md:w-56">
                    <Select value={filterRepo} onValueChange={setFilterRepo}>
                      <SelectTrigger
                        aria-label={t("skills.filter.repo")}
                        className="bg-card border shadow-sm text-foreground"
                      >
                        <SelectValue
                          placeholder={t("skills.filter.repo")}
                          className="text-left truncate"
                        />
                      </SelectTrigger>
                      <SelectContent className="bg-card text-foreground shadow-lg max-h-64 min-w-[var(--radix-select-trigger-width)]">
                        <SelectItem
                          value="all"
                          className="text-left pr-3 [&[data-state=checked]>span:first-child]:hidden"
                        >
                          {t("skills.filter.all")}
                        </SelectItem>
                        {repoOptions.map((repo) => (
                          <SelectItem
                            key={repo}
                            value={repo}
                            className="text-left pr-3 [&[data-state=checked]>span:first-child]:hidden"
                            title={repo}
                          >
                            <span className="truncate block max-w-[200px]">
                              {repo}
                            </span>
                          </SelectItem>
                        ))}
                      </SelectContent>
                    </Select>
                  </div>
                  {/* 安装状态筛选 */}
                  <div className="w-full md:w-36">
                    <Select
                      value={filterStatus}
                      onValueChange={(val) =>
                        setFilterStatus(
                          val as "all" | "installed" | "uninstalled",
                        )
                      }
                    >
                      <SelectTrigger
                        aria-label={t("skills.filter.placeholder")}
                        className="bg-card border shadow-sm text-foreground"
                      >
                        <SelectValue
                          placeholder={t("skills.filter.placeholder")}
                          className="text-left"
                        />
                      </SelectTrigger>
                      <SelectContent className="bg-card text-foreground shadow-lg">
                        <SelectItem
                          value="all"
                          className="text-left pr-3 [&[data-state=checked]>span:first-child]:hidden"
                        >
                          {t("skills.filter.all")}
                        </SelectItem>
                        <SelectItem
                          value="installed"
                          className="text-left pr-3 [&[data-state=checked]>span:first-child]:hidden"
                        >
                          {t("skills.filter.installed")}
                        </SelectItem>
                        <SelectItem
                          value="uninstalled"
                          className="text-left pr-3 [&[data-state=checked]>span:first-child]:hidden"
                        >
                          {t("skills.filter.uninstalled")}
                        </SelectItem>
                      </SelectContent>
                    </Select>
                  </div>
                  {searchQuery && (
                    <p className="mt-2 text-sm text-muted-foreground">
                      {t("skills.count", { count: filteredSkills.length })}
                    </p>
                  )}
                </>
              ) : (
                <>
                  {/* skills.sh 搜索框 */}
                  <div className="relative flex-1 min-w-0">
                    <Search className="absolute left-3 top-1/2 -translate-y-1/2 h-4 w-4 text-muted-foreground" />
                    <Input
                      type="text"
                      aria-label={t("skillsPage.discover.skillsShAria")}
                      placeholder={t("skills.skillssh.searchPlaceholder")}
                      value={skillsShInput}
                      onChange={(e) => setSkillsShInput(e.target.value)}
                      onKeyDown={(e) => {
                        if (e.key === "Enter") handleSkillsShSearch();
                      }}
                      className="pl-9 pr-3"
                    />
                  </div>
                  <Button
                    size="sm"
                    onClick={handleSkillsShSearch}
                    disabled={
                      skillsShInput.trim().length < 2 || fetchingSkillsSh
                    }
                    className="shrink-0"
                  >
                    {fetchingSkillsSh ? (
                      <Loader2 className="h-3.5 w-3.5 mr-1.5 animate-spin" />
                    ) : (
                      <Search className="h-3.5 w-3.5 mr-1.5" />
                    )}
                    {t("skills.search")}
                  </Button>
                </>
              )}
            </div>

            {effectiveSource === "repos" &&
              skills.length > 0 &&
              (loadError || failureMessage) && (
                <Notice
                  tone="warning"
                  title={
                    loadError
                      ? t("skillsPage.discover.loadFailed")
                      : failureMessage
                  }
                  actions={
                    <Button
                      variant="neutral"
                      size="compact"
                      disabled={fetchingDiscoverable}
                      onClick={reload}
                    >
                      {t("common.retry")}
                    </Button>
                  }
                >
                  {loadError
                    ? loadError.description
                    : t("skillsPage.repoFail.discoverBody")}
                </Notice>
              )}
            {/* 内容区域 */}
            {effectiveSource === "repos" ? (
              /* ===== 仓库模式 ===== */
              loading ? (
                <div className="flex items-center justify-center h-64">
                  <RefreshCw className="h-8 w-8 animate-spin text-muted-foreground" />
                </div>
              ) : skills.length === 0 ? (
                <div className="flex flex-col items-center justify-center h-64 text-center">
                  <p className="text-lg font-medium text-foreground">
                    {loadError || failureMessage
                      ? t("skillsPage.discover.loadFailed")
                      : repos.length === 0
                        ? t("skills.repo.empty")
                        : t("skillsPage.discover.noneRead")}
                  </p>
                  <p className="mt-2 text-sm text-muted-foreground">
                    {loadError
                      ? loadError.description
                      : failureMessage ||
                        (repos.length > 0 &&
                          t("skillsPage.discover.noneReadBody", {
                            count: repos.filter((repo) => repo.enabled).length,
                          }))}
                  </p>
                  {(repos.length > 0 || loadError || failureMessage) && (
                    <Button variant="neutral" size="sm" onClick={reload}>
                      {t("common.retry")}
                    </Button>
                  )}
                  <Button
                    variant="link"
                    onClick={() => setRepoManagerOpen(true)}
                    className="mt-3 text-sm font-normal"
                  >
                    {t("skills.addRepo")}
                  </Button>
                </div>
              ) : filteredSkills.length === 0 ? (
                <div className="flex flex-col items-center justify-center h-48 text-center">
                  <p className="text-lg font-medium text-foreground">
                    {t("skills.noResults")}
                  </p>
                  <p className="mt-2 text-sm text-muted-foreground">
                    {t("skills.emptyDescription")}
                  </p>
                </div>
              ) : (
                <div className="grid grid-cols-1 md:grid-cols-2 lg:grid-cols-3 gap-4">
                  {filteredSkills.map((skill) => (
                    <SkillCard
                      key={skill.key}
                      skill={skill}
                      onInstall={handleInstall}
                    />
                  ))}
                </div>
              )
            ) : (
              /* ===== skills.sh 模式 ===== */
              <>
                {skillsShError && !fetchingSkillsSh && (
                  <Notice
                    tone="warning"
                    title={t("skills.skillssh.error")}
                    actions={
                      <Button
                        variant="neutral"
                        size="sm"
                        onClick={refreshSkillsSh}
                      >
                        {t("common.retry")}
                      </Button>
                    }
                  />
                )}
                {searchingSkillsSh ? (
                  <div className="flex items-center justify-center h-64">
                    <Loader2 className="h-8 w-8 animate-spin text-muted-foreground" />
                    <span className="ml-3 text-sm text-muted-foreground">
                      {t("skills.skillssh.loading")}
                    </span>
                  </div>
                ) : skillsShQuery.length < 2 ? (
                  <div className="flex flex-col items-center justify-center h-64 text-center">
                    <Search className="h-12 w-12 text-muted-foreground/30 mb-4" />
                    <p className="text-sm text-muted-foreground">
                      {t("skills.skillssh.searchPlaceholder")}
                    </p>
                  </div>
                ) : accumulatedResults.length === 0 &&
                  skillsShError ? null : accumulatedResults.length === 0 ? (
                  <div className="flex flex-col items-center justify-center h-48 text-center">
                    <p className="text-lg font-medium text-foreground">
                      {t("skills.skillssh.noResults", {
                        query: skillsShQuery,
                      })}
                    </p>
                  </div>
                ) : (
                  <>
                    <div className="grid grid-cols-1 md:grid-cols-2 lg:grid-cols-3 gap-4">
                      {accumulatedResults.map((skill) => (
                        <SkillCard
                          key={skill.key}
                          skill={withStatus({ ...skill, description: "" })}
                          installs={skill.installs}
                          onInstall={handleInstall}
                        />
                      ))}
                    </div>

                    {/* 加载更多 + 底部信息 */}
                    <div className="mt-6 flex flex-col items-center gap-2">
                      {hasMoreSkillsSh && (
                        <Button
                          variant="outline"
                          size="sm"
                          disabled={fetchingSkillsSh}
                          onClick={() =>
                            setSkillsShOffset(
                              (prev) => prev + SKILLSSH_PAGE_SIZE,
                            )
                          }
                        >
                          {fetchingSkillsSh ? (
                            <Loader2 className="h-3.5 w-3.5 mr-1.5 animate-spin" />
                          ) : null}
                          {t("skills.skillssh.loadMore")}
                        </Button>
                      )}
                      <p className="text-xs text-muted-foreground">
                        {t("skills.skillssh.poweredBy")}
                      </p>
                    </div>
                  </>
                )}
              </>
            )}
          </div>
        </div>

        {/* 仓库管理面板 */}
        {repoManagerOpen && (
          <RepoManager
            repos={repos}
            skills={skills}
            failures={repoFailures}
            onAdd={addRepo}
            onRemove={removeRepo}
            onToggle={setRepoEnabled}
            onClose={() => setRepoManagerOpen(false)}
          />
        )}
      </div>
    );
  },
);

SkillsPage.displayName = "SkillsPage";
