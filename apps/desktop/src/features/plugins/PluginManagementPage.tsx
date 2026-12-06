import { useEffect, useRef, useState } from "react";
import { api, pluginText, type PluginDescriptor, type PluginImportFile, type PluginRuntimePhase, type PluginRuntimeStatus } from "../../shared/api";
import { useI18n } from "../../i18n/store";
import { PageActions } from "../../shell/PageActions";
import { PageContent } from "../../shell/layout/PageContent";
import { appStore, useAppStore } from "../../shared/store/appStore";
import { ActionMenu, type ActionMenuItem } from "../../shared/ui/ActionMenu";
import { Button } from "../../shared/ui/Button";
import { Card } from "../../shared/ui/Card";
import controls from "../../shared/ui/Controls.module.scss";
import { Icon } from "../../shared/ui/Icon";
import { addIcon, eyeOffIcon } from "../../shared/ui/icons";
import { Modal } from "../../shared/ui/Modal";
import { useMessage } from "../../shared/ui/message";
import { RedactPanel } from "../redact/RedactPanel";
import { TooltipTrigger } from "../../shared/ui/TooltipTrigger";
import { TruncatedButton } from "../../shared/ui/TruncatedButton";
import { PluginAddPanel, PluginSettingsPanel } from "./PluginResourcePanels";
import { SystemPromptPluginPanel } from "./PluginSystemPromptPanel";
import { PluginVersionKeeperPanel } from "./PluginVersionKeeperPanel";
import styles from "./PluginManagementPage.module.scss";

const SYSTEM_PROMPT_PLUGIN_ID = "system-prompt";
const VERSION_KEEPER_PLUGIN_ID = "version-keeper";
type PluginPanelMode = "add" | "settings" | "prompt" | "version";

export function PluginManagementPage() {
  const { pluginRuntime, plugins } = useAppStore();
  const [progressOpen, setProgressOpen] = useState(false);
  const [starting, setStarting] = useState(false);
  const [selected, setSelected] = useState<{ pluginId: string; mode: PluginPanelMode } | null>(null);
  const [importing, setImporting] = useState(false);
  const [redactOpen, setRedactOpen] = useState(false);
  const cancelRequested = useRef(false);
  const message = useMessage();
  const selectedPlugin = selected ? plugins.find((plugin) => plugin.id === selected.pluginId) ?? null : null;
  const runtimeReady = pluginRuntime?.state === "ready";

  useEffect(() => {
    if (!pluginRuntime) void appStore.refreshPluginRuntime();
  }, [pluginRuntime]);

  useEffect(() => {
    if (pluginRuntime?.state !== "initializing") return;
    if (!cancelRequested.current) setProgressOpen(true);
    const timer = window.setInterval(() => void appStore.refreshPluginRuntime(), 300);
    return () => window.clearInterval(timer);
  }, [pluginRuntime?.state]);

  const initialize = async () => {
    if (starting) return;
    cancelRequested.current = false;
    setStarting(true);
    setProgressOpen(true);
    const status = await appStore.initializePluginRuntime();
    setStarting(false);
    if (!status) {
      setProgressOpen(false);
    } else if (cancelRequested.current && status.state === "initializing") {
      void appStore.cancelPluginRuntimeInitialization();
    }
  };

  const closeProgress = () => {
    setProgressOpen(false);
    cancelRequested.current = true;
    if (pluginRuntime?.state === "initializing") {
      void appStore.cancelPluginRuntimeInitialization();
    }
  };

  const importFromDirectory = async () => {
    if (!runtimeReady || importing) return;
    setImporting(true);
    try {
      const path = await api.pickPluginDirectory(t("选择插件目录"));
      if (!path) return;
      const result = await api.importPluginFromDirectory(path);
      await appStore.refreshPlugins();
      message(t("插件 {name} 已安装", { name: result.name }));
    } catch (cause) {
      message(cause instanceof Error ? cause.message : String(cause), { duration: 5000 });
    } finally {
      setImporting(false);
    }
  };

  const content = <>
    <div className={styles.pluginGrid}>
      <RedactCard onOpen={() => setRedactOpen(true)} />
      {runtimeReady && plugins.map((plugin) => (
        <PluginCard
          key={plugin.id}
          plugin={plugin}
          onOpen={(pluginId, mode) => setSelected({ pluginId, mode })}
        />
      ))}
    </div>
    {!runtimeReady && <RuntimeGate status={pluginRuntime} starting={starting} onInitialize={() => void initialize()} />}
    {runtimeReady && plugins.length === 0 && <div className={styles.empty}>
      <strong>{t("还没有安装插件")}</strong>
      <span>{t("安装插件后会显示在这里。")}</span>
    </div>}
  </>;
  const estimatedHeight = Math.max(320, Math.ceil((plugins.length + 1) / 3) * 180);

  return <>
    <PageActions>
      <TooltipTrigger label={runtimeReady ? t("从目录安装") : t("需要先初始化插件运行时")}>
        <button
          type="button"
          className={controls.iconButton}
          aria-label={t("从目录安装")}
          disabled={!runtimeReady || importing}
          onClick={() => void importFromDirectory()}
        >
          <Icon icon={addIcon} size="1.1em" />
        </button>
      </TooltipTrigger>
    </PageActions>
    <PageContent
      title={t("插件配置")}
      sections={[{ key: "installed-plugins", estimatedHeight, content }]}
    />
    <RuntimeProgressModal
      open={progressOpen}
      status={pluginRuntime}
      starting={starting}
      onClose={closeProgress}
    />
    <Modal
      fullHeight
      open={selectedPlugin !== null}
      title={selected?.mode === "prompt"
        ? t("系统提示词")
        : selected?.mode === "version"
          ? t("版本保持器")
          : selected?.mode === "settings"
            ? t("{name} 账号管理", { name: selectedPlugin?.name ?? "" })
            : t("添加 {name} 账号", { name: selectedPlugin?.name ?? "" })}
      closeLabel={selected?.mode === "prompt" || selected?.mode === "version" ? t("关闭") : undefined}
      onClose={() => setSelected(null)}
      onSubmit={selected?.mode === "prompt" || selected?.mode === "version" ? undefined : () => setSelected(null)}
      submitLabel={t("确定")}
    >
      {selected?.mode === "add" && selectedPlugin && <PluginAddPanel plugin={selectedPlugin} onConfigured={() => setSelected(null)} />}
      {selected?.mode === "settings" && selectedPlugin && <PluginSettingsPanel plugin={selectedPlugin} />}
      {selected?.mode === "prompt" && <SystemPromptPluginPanel />}
      {selected?.mode === "version" && <PluginVersionKeeperPanel />}
    </Modal>
    <Modal open={redactOpen} title={t("脱敏")} closeLabel={t("关闭")} onClose={() => setRedactOpen(false)}>
      <RedactPanel />
    </Modal>
  </>;
}

function RuntimeGate({ status, starting, onInitialize }: { status: PluginRuntimeStatus | null; starting: boolean; onInitialize: () => void }) {
  const checking = status === null;
  const initializing = starting || status?.state === "initializing";
  const failed = status?.state === "failed";
  const unsupported = status?.state === "unsupported";
  const title = checking
    ? t("正在检查插件运行时")
    : failed
      ? t("插件运行时初始化失败")
      : unsupported
        ? t("当前系统不支持插件运行时")
        : t("需要先初始化插件运行时");
  const description = failed
    ? t("请重试初始化")
    : unsupported
      ? status.error ?? t("当前操作系统或 CPU 架构暂不受支持")
      : t("初始化将下载并安装插件运行时。");

  return <div className={styles.gate}>
    <strong>{title}</strong>
    <span>{description}</span>
    {!unsupported && <Button variant="primary" disabled={checking || initializing} onClick={onInitialize}>
      {checking ? t("检查中…") : initializing ? t("初始化中…") : failed ? t("重新初始化插件") : t("初始化插件")}
    </Button>}
  </div>;
}

function RedactCard({ onOpen }: { onOpen: () => void }) {
  return <Card className={styles.pluginCard}>
    <div className={styles.pluginCardTop}>
      <span className={styles.pluginIcon}><Icon icon={eyeOffIcon} size="1.4em" /></span>
      <div className={styles.pluginIdentity}>
        <span className={styles.pluginName}>{t("脱敏")}</span>
        <span className={styles.pluginId}>{t("手机号、密钥、密码发往模型厂商前替换为占位符")}</span>
      </div>
      <span className={`${styles.stateBadge} ${styles.stateReady}`}>{t("内置")}</span>
    </div>
    <div className={styles.pluginMeta}>
      <span>{t("模型回复时自动还原")}</span>
    </div>
    <div className={styles.cardActions}>
      <TruncatedButton size="small" variant="primary" label={t("设置")} onClick={onOpen} />
    </div>
  </Card>;
}

function PluginCard({ plugin, onOpen }: {
  plugin: PluginDescriptor;
  onOpen: (pluginId: string, mode: PluginPanelMode) => void;
}) {
  const { locale } = useI18n();
  const { ports } = useAppStore();
  const message = useMessage();
  const importInput = useRef<HTMLInputElement>(null);
  const [importing, setImporting] = useState(false);
  const systemPrompt = plugin.id === SYSTEM_PROMPT_PLUGIN_ID;
  const versionKeeper = plugin.id === VERSION_KEEPER_PLUGIN_ID
    || plugin.id.includes("version-keeper")
    || plugin.name.includes("版本保持器")
    || plugin.name.toLowerCase().includes("version keeper");
  const hostDriven = systemPrompt || versionKeeper;
  const configured = plugin.providers.some((provider) => provider.configured);
  const accountCount = plugin.resources.reduce((count, resource) => count + resource.resources.length, 0);
  const modelCount = plugin.providers.reduce((count, provider) => count + provider.models.length, 0);
  const subtitle = systemPrompt
    ? t("由宿主在每个 Agent 回合注入系统提示词")
    : versionKeeper
      ? t("查看并保持当前 agent-control 版本")
      : plugin.providers.map((provider) => pluginText(provider.displayName, locale)).join(" · ") || plugin.id;
  const importResource = plugin.resources.find((resource) => resource.import);
  const exportResource = plugin.resources.find((resource) => resource.resources.length > 0);

  const importFiles = async (files: FileList | null) => {
    if (!files?.length || !importResource) return;
    setImporting(true);
    try {
      const entries: PluginImportFile[] = await Promise.all(
        [...files].map(async (file) => ({ name: file.name, content: await file.text() })),
      );
      const result = await api.importPluginResources(plugin.id, importResource.type, entries);
      await appStore.refreshPlugins();
      const summary = t("导入完成：新增 {added}，更新 {updated}", { added: result.added, updated: result.updated });
      if (result.modelSyncError) {
        message(t("账号已保存，但同步模型失败：{error}", { error: result.modelSyncError }), { duration: 5000 });
      } else if (result.warnings.length > 0) {
        message(`${summary} · ${result.warnings.join("; ")}`, { duration: 5000 });
      } else {
        message(summary);
      }
    } catch (cause) {
      message(cause instanceof Error ? cause.message : String(cause), { duration: 5000 });
    } finally {
      setImporting(false);
      if (importInput.current) importInput.current.value = "";
    }
  };

  const moreItems: ActionMenuItem[] = [
    ...(importResource
      ? [
          {
            id: "import",
            label: importing ? t("正在导入…") : t("批量导入"),
            disabled: importing,
            onSelect: () => importInput.current?.click(),
          },
        ]
      : []),
    ...(exportResource
      ? [
          {
            id: "export",
            label: t("批量导出"),
            onSelect: () =>
              void api.openExternalUrl(
                api.pluginResourceExportUrl(
                  ports.service_port,
                  plugin.id,
                  exportResource.type,
                ),
              ),
          },
        ]
      : []),
    ...(plugin.version
      ? [{ id: "version", type: "text" as const, label: `v${plugin.version}` }]
      : []),
  ];

  return (
    <Card className={styles.pluginCard}>
      <div className={styles.pluginCardTop}>
        <img className={styles.pluginIcon} src={plugin.icon} />
        <div className={styles.pluginIdentity}>
          <span className={styles.pluginName}>{plugin.name}</span>
          <span className={styles.pluginId}>{subtitle}</span>
        </div>
        <span
          className={`${styles.stateBadge} ${configured || hostDriven ? styles.stateReady : ""}`}
        >
          {hostDriven ? t("内置") : configured ? t("已配置") : t("未配置")}
        </span>
      </div>
      <div className={styles.pluginMeta}>
        <span>
          {systemPrompt
            ? t("选项保存在插件数据中，下一回合即时生效")
            : versionKeeper
              ? t("锁定安装包并关闭客户端内更新")
              : t("{accounts} 个账号 · {models} 个模型", {
                  accounts: accountCount,
                  models: modelCount,
                })}
        </span>
        {plugin.author && (
          <span className={styles.pluginAuthor}>{plugin.author}</span>
        )}
      </div>
      <div className={styles.cardActions}>
        {systemPrompt ? (
          <TruncatedButton
            size="small"
            variant="primary"
            label={t("编辑提示词")}
            onClick={() => onOpen(plugin.id, "prompt")}
          />
        ) : versionKeeper ? (
          <TruncatedButton
            size="small"
            variant="primary"
            label={t("打开")}
            onClick={() => onOpen(plugin.id, "version")}
          />
        ) : (
          <>
            <TruncatedButton
              size="small"
              variant="primary"
              label={t("添加账号")}
              onClick={() => onOpen(plugin.id, "add")}
            />
            {configured && (
              <TruncatedButton
                size="small"
                label={t("账号管理")}
                onClick={() => onOpen(plugin.id, "settings")}
              />
            )}
            {moreItems.length > 0 && (
              <span className={styles.moreAction}>
                <ActionMenu label={t("更多")} items={moreItems} />
              </span>
            )}
            {importResource && (
              <input
                ref={importInput}
                type="file"
                hidden
                accept={importResource.import?.accept.join(",")}
                multiple={importResource.import?.multiple ?? false}
                onChange={(event) => void importFiles(event.target.files)}
              />
            )}
          </>
        )}
      </div>
    </Card>
  );
}

function RuntimeProgressModal({ open, status, starting, onClose }: { open: boolean; status: PluginRuntimeStatus | null; starting: boolean; onClose: () => void }) {
  const initializing = starting || status?.state === "initializing";
  const downloaded = status?.downloaded_bytes ?? 0;
  const total = status?.total_bytes ?? null;
  const percent = total && total > 0 ? Math.min(100, Math.round((downloaded / total) * 100)) : null;
  const stage = status?.state === "ready"
    ? t("插件运行时初始化完成")
    : status?.state === "failed"
      ? t("插件运行时初始化失败")
      : phaseText(status?.phase ?? null);

  return <Modal
    open={open}
    title={t("初始化插件运行时")}
    closeLabel={status?.state === "ready" ? t("完成") : initializing ? t("取消") : t("关闭")}
    onClose={onClose}
  >
    <div className={styles.progressContent} aria-live="polite">
      <strong>{stage}</strong>
      {status?.phase === "downloading" && <>
        <div
          className={styles.progressBar}
          role="progressbar"
          aria-label={t("下载进度")}
          aria-valuemin={0}
          aria-valuemax={100}
          aria-valuenow={percent ?? undefined}
        >
          <div
            className={styles.progressFill}
            style={{ width: `${percent ?? 100}%` }}
          />
        </div>
        <span>
          {total ? t("已下载 {downloaded} / {total}", { downloaded: formatBytes(downloaded), total: formatBytes(total) }) : t("已下载 {downloaded}", { downloaded: formatBytes(downloaded) })}
        </span>
      </>}
      {status?.state === "failed" && <span className={styles.error}>{t("请重试初始化")}</span>}
      {status?.state === "ready" && <span>{t("插件运行时 {version} 已安装，可以开始使用插件。", { version: status.version })}</span>}
    </div>
  </Modal>;
}

function phaseText(phase: PluginRuntimePhase | null) {
  switch (phase) {
    case "checking": return t("正在检查插件运行时");
    case "downloading": return t("正在下载插件运行时");
    case "verifying": return t("正在验证插件运行时下载文件");
    case "installing": return t("正在安装插件运行时");
    case "validating": return t("正在验证插件运行时");
    default: return t("正在准备插件运行时");
  }
}

function formatBytes(bytes: number) {
  if (bytes < 1024) return `${bytes} B`;
  const units = ["KB", "MB", "GB"];
  let value = bytes / 1024;
  let unit = 0;
  while (value >= 1024 && unit < units.length - 1) {
    value /= 1024;
    unit += 1;
  }
  return `${value < 10 ? value.toFixed(1) : value.toFixed(0)} ${units[unit]}`;
}
