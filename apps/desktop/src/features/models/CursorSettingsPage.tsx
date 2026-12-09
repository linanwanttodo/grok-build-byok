import { useCallback, useEffect, useRef, useState } from "react";
import { useNavigate } from "react-router-dom";
import { api, configuredPluginModels, type AutoModelTier, type AutoRoutingSettings, type CursorPatchStatus, type Model, type ModelInput } from "../../shared/api";
import { CursorCaGate, CursorCaProvider, CursorModelGate, CursorModelProvider } from "./CursorGates";
import { CursorModelCards, cursorModelGroups, type CursorModelGroup, type CursorModelGrouping } from "./CursorModelCards";
import { CursorModelEditor, emptyCursorModelDraft, type CursorModelDraft } from "./CursorModelEditor";
import { CursorModelTestResult, type CursorModelTestState } from "./CursorModelTestResult";
import styles from "./CursorSettings.module.scss";
import { PageContent } from "../../shell/layout/PageContent";
import { ConfirmDialog } from "../../shared/ui/ConfirmDialog";
import { FormField, SecretTextInput, TextInput } from "../../shared/ui/FormControls";
import controls from "../../shared/ui/Controls.module.scss";
import { Icon } from "../../shared/ui/Icon";
import { Modal } from "../../shared/ui/Modal";
import { Select } from "../../shared/ui/Select";
import { Switch } from "../../shared/ui/Switch";
import { TitledCard } from "../../shared/ui/TitledCard";
import { TooltipTrigger } from "../../shared/ui/TooltipTrigger";
import { addIcon } from "../../shared/ui/icons";
import { useMessage } from "../../shared/ui/message";
import { PageActions } from "../../shell/PageActions";
import { appStore, useAppStore } from "../../shared/store/appStore";

export function CursorSettingsPage() {
  const { models, cursorHarness, cursorBusy, plugins } = useAppStore();
  const navigate = useNavigate();
  const message = useMessage();
  const [draft, setDraft] = useState<CursorModelDraft | null>(null);
  const [editing, setEditing] = useState<Model | null>(null);
  const [modelOptions, setModelOptions] = useState<string[]>([]);
  const [discovering, setDiscovering] = useState(false);
  const [caCommand, setCaCommand] = useState<string | null>(null);
  const [waitingForCaRefresh, setWaitingForCaRefresh] = useState(false);
  const [deleting, setDeleting] = useState<Model | null>(null);
  const [confirmDisableTakeover, setConfirmDisableTakeover] = useState(false);
  const [testingModelHashes, setTestingModelHashes] = useState<Set<string>>(() => new Set());
  const [modelTestResults, setModelTestResults] = useState<Map<string, CursorModelTestState>>(() => new Map());
  const [savingAndTesting, setSavingAndTesting] = useState(false);
  const [batchTesting, setBatchTesting] = useState(false);
  const [grouping, setGrouping] = useState<CursorModelGrouping>("flat");
  const [settingsGroup, setSettingsGroup] = useState<CursorModelGroup | null>(null);
  const [groupNameDraft, setGroupNameDraft] = useState("");
  const [groupBaseUrlDraft, setGroupBaseUrlDraft] = useState("");
  const [groupApiKeyDraft, setGroupApiKeyDraft] = useState("");
  const [groupSettingsBusy, setGroupSettingsBusy] = useState(false);
  const [autoRouting, setAutoRouting] = useState<AutoRoutingSettings | null>(null);
  const [routingGroups, setRoutingGroups] = useState<string[]>([]);
  const [defaultModel, setDefaultModel] = useState<string | null>(null);
  const [autoSaving, setAutoSaving] = useState(false);
  const [autoCollapsed, setAutoCollapsed] = useState(true);
  const [patchCollapsed, setPatchCollapsed] = useState(true);
  const [glassLanguage, setGlassLanguage] = useState("system");
  const [patchStatus, setPatchStatus] = useState<CursorPatchStatus | null>(null);
  const [patching, setPatching] = useState(false);
  // A Cursor update replaces main.js and silently drops the patch; the Agent
  // card must say so instead of claiming the routing is fine.
  useEffect(() => { setPatchStatus(cursorHarness?.patch ?? null); }, [cursorHarness]);
  const activeModelTests = useRef(new Map<string, { testId: string; controller: AbortController; cancelling: boolean }>());
  const caReady = cursorHarness?.ca === "ready";
  const cursorTakenOver = cursorHarness?.settings_applied ?? false;
  const takeoverLabel = cursorTakenOver ? t("关闭本地接管Agent") : t("开启本地接管Agent");
  const pluginModels = configuredPluginModels(plugins);
  const testTargets = [
    ...models.map((model) => ({ model_hash: model.model_hash, display_name: model.display_name })),
    ...pluginModels.map((model) => ({ model_hash: model.id, display_name: model.displayName })),
  ];
  const providerGroups = cursorModelGroups(models, "provider");
  const typeGroups = cursorModelGroups(models, "type");
  const canGroupByProvider = providerGroups.length > 1;
  const canGroupByType = typeGroups.length > 1;

  useEffect(() => {
    if ((grouping === "provider" && !canGroupByProvider) || (grouping === "type" && !canGroupByType)) {
      setGrouping("flat");
    }
  }, [canGroupByProvider, canGroupByType, grouping]);

  useEffect(() => {
    if (caCommand) void api.copyCursorText(caCommand);
  }, [caCommand]);

  useEffect(() => {
    const report = (cause: unknown) => message(cause instanceof Error ? cause.message : String(cause));
    void api.desktopSettings().then((next) => setGlassLanguage(next.glass_language)).catch(report);
  }, [message]);

  const changeGlassLanguage = async (value: string) => {
    try {
      const settings = await api.desktopSettings();
      const saved = await api.setDesktopSettings({ ...settings, glass_language: value });
      setGlassLanguage(saved.glass_language);
      message(t("Grok Build 界面语言已保存，重启 Grok Build 后生效"));
    } catch (cause) {
      message(errorText(cause));
    }
  };

  useEffect(() => {
    const report = (cause: unknown) => message(cause instanceof Error ? cause.message : String(cause));
    void api.autoRoutingSettings().then(setAutoRouting).catch(report);
    void api.defaultModel().then(setDefaultModel).catch(report);
    void api.aliases().then((aliases) => setRoutingGroups(
      aliases.filter((alias) => alias.enabled && alias.available).map((alias) => alias.name),
    )).catch(report);
    void api.cursorPatchStatus().then(setPatchStatus).catch(report);
  }, [message]);

  const saveAutoRouting = async (settings: AutoRoutingSettings) => {
    setAutoSaving(true);
    try {
      setAutoRouting(await api.setAutoRoutingSettings(settings));
    } catch (cause) {
      message(errorText(cause));
    } finally {
      setAutoSaving(false);
    }
  };

  const updateAutoRouting = (patch: Partial<AutoRoutingSettings>) => {
    if (!autoRouting) return;
    void saveAutoRouting({ ...autoRouting, ...patch });
  };

  const autoTierOf = (modelId: string) =>
    autoRouting?.model_tiers.find((tag) => tag.model_id === modelId)?.tier ?? "";
  const setAutoTier = (modelId: string, tier: string) => {
    if (!autoRouting) return;
    const rest = autoRouting.model_tiers.filter((tag) => tag.model_id !== modelId);
    const next = tier ? [...rest, { model_id: modelId, tier: tier as AutoModelTier }] : rest;
    void saveAutoRouting({ ...autoRouting, model_tiers: next });
  };

  const saveDefaultModel = async (modelId: string) => {
    setAutoSaving(true);
    try {
      setDefaultModel(await api.setDefaultModel(modelId || null));
    } catch (cause) {
      message(errorText(cause));
    } finally {
      setAutoSaving(false);
    }
  };

  const initializeCa = async () => {
    const status = await appStore.initializeCursorCa();
    if (status?.ca === "untrusted" && status.ca_install_command) setCaCommand(status.ca_install_command);
  };
  const openNew = () => {
    const next = emptyCursorModelDraft();
    next.model.sort_order = models.length + 1;
    setEditing(null);
    setModelOptions([]);
    setDraft(next);
  };
  const openEdit = (model: Model) => {
    setEditing(model);
    setModelOptions([model.model_id]);
    setDraft({
      providerId: `builtin/${model.type}`,
      model: modelInput(model),
      openAIExtraParamsText: JSON.stringify(model.openai_extra_params, null, 2),
      customHeadersText: JSON.stringify(model.custom_headers, null, 2),
      anthropicExtraParamsText: JSON.stringify(model.anthropic_extra_params, null, 2),
    });
  };
  const discover = async (silent = false): Promise<boolean> => {
    if (!draft) return false;
    setDiscovering(true);
    try {
      const custom_headers = parseHeaders(draft.customHeadersText);
      const result = await api.discoverModels({
        type: draft.model.type,
        base_url: draft.model.base_url.trim(),
        api_key: draft.model.api_key.trim(),
        custom_headers_enabled: draft.model.custom_headers_enabled,
        custom_headers,
      });
      setModelOptions([...new Set(result.models)]);
      return true;
    } catch (cause) {
      if (!silent) message(errorText(cause));
      return false;
    } finally {
      setDiscovering(false);
    }
  };
  const persist = async (): Promise<Model | null> => {
    if (!draft) return null;
    const input = draftInput(draft);
    if (editing) return appStore.updateCursorModel(editing.model_hash, input);
    return (await appStore.createModels([input]))?.[0] ?? null;
  };
  const save = async () => {
    try {
      if (await persist()) {
        setDraft(null);
        setEditing(null);
      }
    } catch (cause) {
      message(errorText(cause));
    }
  };
  const cancelModelTest = async (modelHash: string) => {
    const active = activeModelTests.current.get(modelHash);
    if (!active || active.cancelling) return;
    active.cancelling = true;
    active.controller.abort();
    try {
      await api.cancelModelTest(modelHash, active.testId);
    } catch (cause) {
      message(t("取消测试失败：{error}", { error: errorText(cause) }), { duration: 5000 });
    }
  };
  const cancelAllModelTests = async () => {
    await Promise.all([...activeModelTests.current.keys()].map((modelHash) => cancelModelTest(modelHash)));
  };
  const testModel = async (model: { model_hash: string; display_name: string }, notify = true): Promise<"success" | "failure" | "cancelled"> => {
    if (activeModelTests.current.has(model.model_hash)) {
      await cancelModelTest(model.model_hash);
      return "cancelled";
    }
    const active = { testId: crypto.randomUUID(), controller: new AbortController(), cancelling: false };
    activeModelTests.current.set(model.model_hash, active);
    setTestingModelHashes((current) => new Set(current).add(model.model_hash));
    try {
      const result = await api.testModel(model.model_hash, active.testId, active.controller.signal);
      setModelTestResults((current) => new Map(current).set(model.model_hash, { status: "success", result }));
      if (notify) message(t("模型 {model} 连通性测试成功（{duration} ms）", { model: model.display_name, duration: result.duration_ms }));
      return "success";
    } catch (cause) {
      if (active.cancelling || active.controller.signal.aborted) {
        setModelTestResults((current) => new Map(current).set(model.model_hash, { status: "cancelled" }));
        return "cancelled";
      }
      const error = errorText(cause);
      setModelTestResults((current) => new Map(current).set(model.model_hash, { status: "error", error }));
      if (notify) message(t("连通性测试失败：{error}", { error }), { duration: 5000 });
      return "failure";
    } finally {
      if (activeModelTests.current.get(model.model_hash) === active) activeModelTests.current.delete(model.model_hash);
      setTestingModelHashes((current) => {
        const next = new Set(current);
        next.delete(model.model_hash);
        return next;
      });
    }
  };
  const saveAndTest = async () => {
    setSavingAndTesting(true);
    let saved: Model | null = null;
    try {
      saved = await persist();
    } catch (cause) {
      message(errorText(cause));
    } finally {
      setSavingAndTesting(false);
    }
    if (!saved) return;
    setEditing(saved);
    await testModel(saved);
    await appStore.refresh();
  };
  const testAllModels = async () => {
    if (!testTargets.length || batchTesting) return;
    setBatchTesting(true);
    try {
      const results = await Promise.all(testTargets.map((model) => testModel(model, false)));
      const successful = results.filter((result) => result === "success").length;
      const failed = results.filter((result) => result === "failure").length;
      const cancelled = results.filter((result) => result === "cancelled").length;
      message(cancelled > 0
        ? t("连通性测试已取消：成功 {successful}，失败 {failed}", { successful, failed })
        : failed === 0
          ? t("全部 {count} 个模型连通性测试成功", { count: testTargets.length })
          : t("连通性测试完成：成功 {successful}，失败 {failed}", { successful, failed }),
      { duration: failed === 0 && cancelled === 0 ? 2400 : 5000 });
    } finally {
      setBatchTesting(false);
    }
  };
  const duplicateModel = async (model: Model) => {
    const names = new Set(models.map((item) => item.display_name));
    const baseName = t("{name} 副本", { name: model.display_name });
    let displayName = baseName;
    let suffix = 2;
    while (names.has(displayName)) {
      displayName = `${baseName} ${suffix}`;
      suffix += 1;
    }
    const created = await appStore.createModels([{
      ...modelInput(model),
      sort_order: models.length + 1,
      display_name: displayName,
    }]);
    if (created) message(t("模型已复制"));
  };
  const openGroupSettings = (group: CursorModelGroup) => {
    setGroupNameDraft(group.models.find((model) => model.group_name?.trim())?.group_name?.trim() ?? "");
    setGroupBaseUrlDraft(sharedValue(group.models.map((model) => model.base_url)) ?? "");
    setGroupApiKeyDraft(sharedValue(group.models.map((model) => model.api_key)) ?? "");
    setSettingsGroup(group);
  };
  const saveGroupSettings = async () => {
    if (!settingsGroup) return;
    const group_name = groupNameDraft.trim() || null;
    const base_url = groupBaseUrlDraft.trim();
    const api_key = groupApiKeyDraft.trim();
    setGroupSettingsBusy(true);
    try {
      for (const model of settingsGroup.models) {
        const input: ModelInput = {
          ...modelInput(model),
          group_name,
          ...(base_url ? { base_url } : {}),
          ...(api_key ? { api_key } : {}),
        };
        if (input.group_name === (model.group_name ?? null)
          && input.base_url === model.base_url
          && input.api_key === model.api_key) continue;
        await api.updateModel(model.model_hash, input);
      }
      await appStore.refresh();
      setSettingsGroup(null);
    } catch (cause) {
      message(errorText(cause));
    } finally {
      setGroupSettingsBusy(false);
    }
  };
  const reorderModels = useCallback(async (modelHashes: string[]) => {
    if (!await appStore.reorderCursorModels(modelHashes)) {
      message(appStore.getSnapshot().error || t("排序失败"));
    }
  }, [message]);

  const list = <CursorModelCards
    models={models}
    pluginModels={pluginModels}
    grouping={grouping}
    disabled={cursorBusy}
    testingModelHashes={testingModelHashes}
    testResults={modelTestResults}
    onTest={(model) => void testModel(model)}
    onEdit={openEdit}
    onDuplicate={(model) => void duplicateModel(model)}
    onDelete={setDeleting}
    onTestPluginModel={(model) => void testModel({ model_hash: model.id, display_name: model.displayName })}
    onPluginSettings={() => navigate("/plugins")}
    onReorder={reorderModels}
    onGroupSettings={openGroupSettings}
  />;

  const refreshCa = async () => {
    await appStore.refresh();
    if (appStore.getSnapshot().cursorHarness?.ca !== "ready") setWaitingForCaRefresh(false);
  };
  const openCaTerminal = () => {
    if (caCommand) void api.openCursorCaInstallTerminal(caCommand).catch((cause) => message(errorText(cause)));
    setCaCommand(null);
    setWaitingForCaRefresh(true);
  };
  const applyCursorPatch = async () => {
    try {
      setPatching(true);
      const next = await api.applyCursorPatch();
      setPatchStatus(next);
      message(t("Cursor 本地路由修复已应用"));
      if (next.applied && cursorTakenOver) {
        await api.restartCursor();
        await appStore.refresh();
      }
    } catch (cause) {
      message(errorText(cause));
    } finally {
      setPatching(false);
    }
  };
  const removeCursorPatch = async () => {
    try {
      setPatching(true);
      setPatchStatus(await api.removeCursorPatch());
      message(t("Cursor 本地路由修复已撤销"));
    } catch (cause) {
      message(errorText(cause));
    } finally {
      setPatching(false);
    }
  };
  const autoModelOptions = [
    ...models.map((model) => ({ value: model.model_hash, label: model.display_name })),
    ...pluginModels.map((model) => ({ value: model.id, label: model.displayName })),
    ...routingGroups.map((name) => ({ value: name, label: name })),
  ];
  const content = <CursorCaProvider><CursorCaGate busy={cursorBusy} waitingForRefresh={waitingForCaRefresh} onInitialize={() => void initializeCa()} onRefresh={() => void refreshCa()}>
    <div className={styles.page}>
      <TitledCard
        title={t("本地路由修复")}
        collapsed={patchCollapsed}
        onToggle={() => setPatchCollapsed((collapsed) => !collapsed)}
        action={<Switch
          checked={patchStatus?.applied ?? false}
          disabled={patching || !patchStatus?.supported}
          label={patchStatus?.applied ? t("已修复") : t("未修复")}
          onChange={(enabled) => void (enabled ? applyCursorPatch() : removeCursorPatch())}
        />}
      >
        <div className={styles.autoRow}>
          <div>
            <strong>{patchStatus?.applied
              ? t("Cursor {version} 已修复", { version: patchStatus.version ?? "" })
              : patchStatus?.needs_patch
                ? t("Cursor 3.32 需要本地路由修复")
                : patchStatus?.supported
                  ? t("当前 Cursor 版本无需修复")
                  : t("未找到 Cursor 安装")}</strong>
            <small>{patchStatus?.applied
              ? t("BYOK 模型目录和 Agent 请求会回到本地后端。Cursor 更新后需要重新应用。")
              : patchStatus?.needs_patch
                ? t("Cursor 3.32 不再把测试后端地址传给渲染进程，BYOK 模型会消失、Agent 会报模型错误。应用补丁时会弹出系统密码框。")
                : patchStatus?.supported
                  ? t("当前 Cursor 版本无需修复。")
                  : t("未找到 Cursor 安装。")}</small>
            {patchStatus?.error && <small>{patchStatus.error}</small>}
            {patching && <small>{t("处理中…")}</small>}
          </div>
        </div>
        <div className={styles.autoRow}>
          <div>
            <strong>{t("Grok Build 界面语言")}</strong>
            <small>{t("写入 Grok Build 玻璃界面的语言偏好，重启 Grok Build 后生效。")}</small>
          </div>
          <Select
            value={glassLanguage}
            ariaLabel={t("Grok Build 界面语言")}
            options={GLASS_LANGUAGE_OPTIONS}
            onChange={(value) => void changeGlassLanguage(value)}
          />
        </div>
      </TitledCard>
      <TitledCard
        title={t("Auto 路由")}
        collapsed={autoCollapsed}
        onToggle={() => setAutoCollapsed((collapsed) => !collapsed)}
        action={<Switch
          checked={autoRouting?.auto_uses_custom ?? false}
          disabled={autoSaving || autoRouting === null}
          label={t("Auto 使用自定义模型")}
          onChange={(enabled) => updateAutoRouting({ auto_uses_custom: enabled })}
        />}
      >
        <>
          <div className={styles.autoRow}>
            <div>
              <strong>{t("默认模型")}</strong>
              <small>{t("默认路由使用的模型，也是智能路由的兜底模型。")}</small>
            </div>
            <div className={styles.autoSelect}>
              <Select
                value={defaultModel ?? ""}
                ariaLabel={t("默认模型")}
                disabled={autoSaving || autoModelOptions.length === 0}
                options={autoModelOptions.length > 0 ? autoModelOptions : [{ value: "", label: t("加载中…") }]}
                onChange={(modelId) => void saveDefaultModel(modelId)}
              />
            </div>
          </div>
          <div className={styles.autoRow}>
            <div>
              <strong>{t("路由方式")}</strong>
              <small>{t("默认路由固定使用默认模型；智能路由按问题复杂度在标注了档位的模型间选择。")}</small>
            </div>
            <div className={styles.autoModeGroup} role="group" aria-label={t("路由方式")}>
              <button
                type="button"
                aria-pressed={autoRouting?.mode !== "smart"}
                disabled={autoSaving || autoRouting === null}
                onClick={() => updateAutoRouting({ mode: "default" })}
              >
                {t("默认路由")}
              </button>
              <button
                type="button"
                aria-pressed={autoRouting?.mode === "smart"}
                disabled={autoSaving || autoRouting === null}
                onClick={() => updateAutoRouting({ mode: "smart" })}
              >
                {t("智能路由")}
              </button>
            </div>
          </div>
          {autoRouting?.mode === "smart" && <div className={styles.autoTiers}>
            <div className={styles.autoTierHeader}>
              <strong>{t("模型档位")}</strong>
              <small>{t("智能路由按请求复杂度选择：短问答用快速档，多文件或带 diff 用推理档，其余用均衡档。未标注的模型不参与智能路由。")}</small>
            </div>
            {autoModelOptions.map((option) => (
              <div className={styles.autoTierRow} key={option.value}>
                <span>{option.label}</span>
                <div className={styles.autoSelect}>
                  <Select
                    value={autoTierOf(option.value)}
                    ariaLabel={option.label}
                    disabled={autoSaving}
                    options={[
                      { value: "", label: t("未设置") },
                      { value: "fast", label: t("快速") },
                      { value: "balanced", label: t("均衡") },
                      { value: "reasoning", label: t("推理") },
                    ]}
                    onChange={(tier) => setAutoTier(option.value, tier)}
                  />
                </div>
              </div>
            ))}
          </div>}
        </>
      </TitledCard>
      <CursorModelProvider><CursorModelGate busy={cursorBusy} onAdd={openNew}>{list}</CursorModelGate></CursorModelProvider>
    </div>
  </CursorCaGate></CursorCaProvider>;

  const editorTestState = editing ? modelTestResults.get(editing.model_hash) : undefined;
  const editorTesting = Boolean(editing && testingModelHashes.has(editing.model_hash));
  const activeGroups = grouping === "provider" ? providerGroups : typeGroups;
  const pluginSectionHeight = pluginModels.length > 0 ? 60 + pluginModels.length * 56 : 0;
  const estimatedModelHeight = grouping === "flat"
    ? Math.max(380, Math.ceil(models.length / 3) * 196 + pluginSectionHeight)
    : Math.max(380, activeGroups.reduce((height, group) => height + 60 + group.models.length * 56, 0) + Math.max(0, activeGroups.length - 1) * 20 + pluginSectionHeight);

  return <>
    <PageActions position="left">
      <div className={styles.takeoverActions}>
        <TooltipTrigger label={t("仅表示本机代理配置，不验证 Remote SSH 连接。")}>
          <span className={styles.takeoverStatus}>{cursorTakenOver ? t("本地已接管") : t("本地未接管")}</span>
        </TooltipTrigger>
        <TooltipTrigger label={takeoverLabel}>
          <Switch
            checked={cursorTakenOver}
            disabled={cursorBusy || (!cursorTakenOver && !caReady)}
            label={takeoverLabel}
            onChange={(enabled) => {
              if (enabled) void appStore.setCursorEnabled(true);
              else setConfirmDisableTakeover(true);
            }}
          />
        </TooltipTrigger>
        {testTargets.length > 0 && <div className={styles.groupActions} role="group" aria-label={t("操作")}>
          <button type="button" aria-pressed={grouping === "flat"} onClick={() => setGrouping("flat")}>{t("默认平铺")}</button>
          {canGroupByProvider && <button type="button" aria-pressed={grouping === "provider"} onClick={() => setGrouping("provider")}>{t("按供应商")}</button>}
          {canGroupByType && <button type="button" aria-pressed={grouping === "type"} onClick={() => setGrouping("type")}>{t("按类型")}</button>}
          <button type="button" disabled={cursorBusy || (!batchTesting && testingModelHashes.size > 0)} onClick={() => void (batchTesting ? cancelAllModelTests() : testAllModels())}>{batchTesting ? t("取消全部测试") : t("一键测试")}</button>
        </div>}
      </div>
    </PageActions>
    <PageActions>
      <TooltipTrigger label={caReady ? t("添加模型") : t("请先初始化 CA")}><button className={controls.iconButton} aria-label={t("添加模型")} disabled={!caReady || cursorBusy} onClick={openNew}><Icon icon={addIcon} size="1.1em" /></button></TooltipTrigger>
    </PageActions>
    <PageContent title="Agent" sections={[{ key: "cursor-settings", estimatedHeight: estimatedModelHeight, content }]} />
    <ConfirmDialog
      open={confirmDisableTakeover}
      title={t("关闭接管Agent？")}
      cancelLabel={t("取消")}
      confirmLabel={t("关闭接管")}
      onCancel={() => setConfirmDisableTakeover(false)}
      onConfirm={() => {
        setConfirmDisableTakeover(false);
        void appStore.setCursorEnabled(false);
      }}
    >
      <p>{t("关闭后将移除 Cursor 本地代理配置。如果你需要登陆官方账号，通常不需要关闭操作，推荐直接登陆你的账号即可(byok模型与官方账号的模型已支持无缝衔接)，是否继续关闭并清理代理？")}</p>
    </ConfirmDialog>
    <Modal fullHeight open={draft !== null} title={editing ? t("编辑模型") : t("添加模型")} banner={draft && (editorTesting || editorTestState) ? <CursorModelTestResult state={editorTestState} testing={editorTesting} /> : undefined} busy={cursorBusy || savingAndTesting} onClose={() => { if (editing && editorTesting) void cancelModelTest(editing.model_hash); setDraft(null); setEditing(null); }} onSubmit={() => void save()} submitLabel={t("保存")} secondaryAction={<button type="button" className={controls.secondary} disabled={cursorBusy || savingAndTesting} onClick={() => void (editorTesting && editing ? cancelModelTest(editing.model_hash) : saveAndTest())}>{savingAndTesting ? t("处理中…") : editorTesting ? t("取消测试") : t("保存并测试")}</button>}>
      {draft && <>
        <CursorModelEditor draft={draft} modelOptions={modelOptions} discovering={discovering} onChange={setDraft} onDiscover={discover} />
      </>}
    </Modal>
    <ConfirmDialog open={caCommand !== null} title={t("安装本地 CA")} cancelLabel={t("关闭")} confirmLabel={t("打开终端")} onCancel={() => setCaCommand(null)} onConfirm={openCaTerminal}>
      <div className={styles.editor}><strong>{t("需要授权安装证书")}</strong><span>{t("安装命令已自动复制。点击“打开终端”，将命令粘贴到终端中执行，并按提示输入密码。")}</span><pre className={styles.command}>{caCommand}</pre></div>
    </ConfirmDialog>
    <Modal open={settingsGroup !== null} title={t("分组设置")} busy={groupSettingsBusy || cursorBusy} onClose={() => setSettingsGroup(null)} onSubmit={() => void saveGroupSettings()} submitLabel={t("保存")}>
      {settingsGroup && <div className={styles.editor}>
        <FormField label={t("分组名称")} hint={t("应用于该分组下的全部模型，并作为 Cursor 模型选择器中的徽章标签；清空则恢复显示服务器域名。")}>
          <TextInput placeholder={settingsGroup.key} value={groupNameDraft} onChange={(event) => setGroupNameDraft(event.target.value)} />
        </FormField>
        <FormField label={t("服务器地址")} hint={t("修改后应用于该分组下的全部模型；留空保持各模型现有配置不变。")}>
          <TextInput placeholder={t("留空保持不变")} value={groupBaseUrlDraft} onChange={(event) => setGroupBaseUrlDraft(event.target.value)} />
        </FormField>
        <FormField label="API Key" hint={t("修改后应用于该分组下的全部模型；留空保持各模型现有配置不变。")}>
          <SecretTextInput placeholder={t("留空保持不变")} autoComplete="off" value={groupApiKeyDraft} onChange={(event) => setGroupApiKeyDraft(event.target.value)} />
        </FormField>
      </div>}
    </Modal>
    <ConfirmDialog open={deleting !== null} title={t("删除模型")} cancelLabel={t("取消")} confirmLabel={t("删除")} onCancel={() => setDeleting(null)} onConfirm={() => { if (deleting) void appStore.deleteModel(deleting.model_hash); setDeleting(null); }}><p>{t("确定删除这个模型吗？")}</p></ConfirmDialog>
  </>;
}

const GLASS_LANGUAGE_OPTIONS = [
  { value: "system", label: t("系统默认") },
  { value: "pt", label: "Português (Brasil)" },
  { value: "de", label: "Deutsch" },
  { value: "fr", label: "Français" },
  { value: "ko", label: "한국어" },
  { value: "zh-CN", label: "简体中文" },
  { value: "pt-PT", label: "Português (Portugal)" },
  { value: "ja", label: "日本語" },
  { value: "sv", label: "Svenska" },
  { value: "es", label: "Español" },
  { value: "en", label: "English" },
];

function modelInput(model: Model): ModelInput {
  const { model_hash: _hash, created_at_ms: _created, updated_at_ms: _updated, ...input } = model;
  return input;
}

/** 组内所有模型取值一致时返回该值,否则返回 null(表单留空表示保持不变)。 */
function sharedValue(values: string[]): string | null {
  const [first, ...rest] = values;
  if (first === undefined) return null;
  return rest.every((value) => value === first) ? first : null;
}

function draftInput(draft: CursorModelDraft): ModelInput {
  const model = {
    ...draft.model,
    display_name: draft.model.display_name.trim(),
    base_url: draft.model.base_url.trim(),
    api_key: draft.model.api_key.trim(),
    tooltip_data: draft.model.tooltip_data.trim(),
    model_id: draft.model.model_id.trim(),
    openai_extra_params: parseObject(draft.openAIExtraParamsText, t("OpenAI 额外参数")),
    custom_headers: parseHeaders(draft.customHeadersText),
    anthropic_extra_params: parseObject(draft.anthropicExtraParamsText, t("Anthropic 额外参数")),
  };
  if (!model.display_name || !model.base_url || !model.api_key || !model.tooltip_data || !model.model_id) throw new Error(t("服务器地址或完整请求 URL、API Key、模型名称、显示名称和备注不能为空"));
  for (const [label, value] of [[t("上下文窗口 Token"), model.context_window_tokens], [t("最大输出 Token"), model.type === "openai" ? model.max_completion_tokens : model.anthropic_max_tokens], [t("思考预算 Token"), model.thinking_budget_tokens]] as const) {
    if (value !== null && (!Number.isSafeInteger(value) || value <= 0)) throw new Error(t("{label} 必须是大于 0 的整数", { label }));
  }
  return model;
}

function parseHeaders(text: string): Record<string, string> {
  const parsed = parseObject(text, t("自定义 Headers"));
  if (Object.values(parsed).some((value) => typeof value !== "string")) throw new Error(t("自定义 Headers 的值必须都是字符串"));
  return parsed as Record<string, string>;
}

function parseObject(text: string, label: string): Record<string, unknown> {
  let parsed: unknown;
  try { parsed = JSON.parse(text || "{}"); } catch { throw new Error(t("{label} 必须是有效 JSON", { label })); }
  if (!parsed || Array.isArray(parsed) || typeof parsed !== "object") throw new Error(t("{label} 必须是 JSON 对象", { label }));
  return parsed as Record<string, unknown>;
}

function errorText(cause: unknown) {
  return cause instanceof Error ? cause.message : String(cause);
}
