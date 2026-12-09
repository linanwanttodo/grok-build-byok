import { useEffect, useState } from "react";
import type { IconifyIcon } from "@iconify/react/offline";
import KeepAliveRouteOutlet from "keepalive-for-react-router";
import { NavLink, useLocation } from "react-router-dom";
import cursorIconUrl from "../shared/assets/icons/cursor.svg";
import { PageLayout } from "./layout/PageLayout";
import { Card } from "../shared/ui/Card";
import controls from "../shared/ui/Controls.module.scss";
import { Icon } from "../shared/ui/Icon";
import { TooltipTrigger } from "../shared/ui/TooltipTrigger";
import { flatColorAboutIcon, flatColorAreaChartIcon, flatColorBarChartIcon, flatColorOrganizationIcon, flatColorSalesPerformanceIcon, flatColorSettingsIcon, providerIcon, refreshIcon, userIcon } from "../shared/ui/icons";
import { VirtualList } from "../shared/virtual/VirtualList";
import { appStore, useAppStore } from "../shared/store/appStore";
import { useUpdateStore } from "../shared/store/updateStore";
import styles from "./AppLayout.module.scss";
import { PageActionsTarget } from "./PageActions";
import { Switch } from "../shared/ui/Switch";

type MenuItem =
  | { kind: "page"; path: string; label: string; icon: IconifyIcon | string }
  | { kind: "group"; label: string };

const keptAlivePages = ["/", "/calls", "/settings", "/aliases", "/harness/cursor", "/accounts", "/remote-ssh", "/plugins", "/tutorial", "/diagnostics"];

export function AppLayout() {
  const { busy, cursorBusy, cursorHarness } = useAppStore();
  const { availableVersion } = useUpdateStore();
  const location = useLocation();
  const [leftActionTarget, setLeftActionTarget] = useState<HTMLDivElement | null>(null);
  const [rightActionTarget, setRightActionTarget] = useState<HTMLDivElement | null>(null);
  // The tray toggle and external launches change Cursor's state without going
  // through this window; poll so the sidebar switch shows the live state.
  useEffect(() => {
    const sync = () => {
      if (document.visibilityState === "visible") void appStore.refreshCursorHarness();
    };
    sync();
    const timer = window.setInterval(sync, 5000);
    document.addEventListener("visibilitychange", sync);
    window.addEventListener("focus", sync);
    return () => {
      window.clearInterval(timer);
      document.removeEventListener("visibilitychange", sync);
      window.removeEventListener("focus", sync);
    };
  }, []);
  // The takeover is on, but Cursor is not patched: every Agent run bypasses
  // the local service. A Cursor update replaces main.js and drops the patch.
  const routingBroken = Boolean(cursorHarness?.settings_applied && cursorHarness.patch && !cursorHarness.patch.applied);
  const menuItems: MenuItem[] = [
    { kind: "page", path: "/", label: t("数据概览"), icon: flatColorAreaChartIcon },
    { kind: "page", path: "/calls", label: t("调用详细"), icon: flatColorSalesPerformanceIcon },
    { kind: "group", label: t("模型配置") },
    { kind: "page", path: "/aliases", label: t("路由组"), icon: flatColorOrganizationIcon },
    { kind: "page", path: "/harness/cursor", label: "Agent", icon: cursorIconUrl },
    { kind: "group", label: t("设置") },
    { kind: "page", path: "/accounts", label: t("账号"), icon: userIcon },
    { kind: "page", path: "/remote-ssh", label: "Remote SSH", icon: flatColorOrganizationIcon },
    { kind: "page", path: "/tutorial", label: t("使用教程"), icon: flatColorAboutIcon },
    { kind: "page", path: "/plugins", label: t("插件配置"), icon: providerIcon },
    { kind: "page", path: "/diagnostics", label: t("诊断报告"), icon: flatColorBarChartIcon },
    { kind: "page", path: "/settings", label: t("系统设置"), icon: flatColorSettingsIcon },
  ];

  return <PageLayout className={styles.root}>
    <Card as="aside" className={styles.menuCard}>
      <nav className={styles.navigation} aria-label={t("主菜单")}>
        <VirtualList
          items={menuItems}
          itemKey={(item) => item.kind === "group" ? `group-${item.label}` : item.path}
          estimatedItemHeight={32}
          itemGap={1}
          className={`${styles.navigationList} scroll-shadow-bottom`}
        >
          {(item) => item.kind === "group"
          ? <div className={styles.navigationGroup} key={`group-${item.label}`}>{item.label}</div>
          : <div className={styles.navigationRow} key={item.path}>
            <NavLink to={item.path} end={item.path === "/"}>
              {typeof item.icon === "string"
                ? <Icon src={item.icon} size="1.3em" />
                : <Icon icon={item.icon} size="1.3em" />}
              <span>{item.label}</span>
              {item.path === "/harness/cursor" && cursorHarness && <span
                className={styles.menuStatusTag}
                data-taken={cursorHarness.settings_applied && !routingBroken || undefined}
                data-broken={routingBroken || undefined}
                title={routingBroken
                  ? t("Cursor 升级会冲掉本地路由修复，Agent 请求会绕过本地后端。请到 Agent 页面重新应用修复。")
                  : t("仅表示本机代理配置，不验证 Remote SSH 连接。")}
              >
                {routingBroken
                  ? t("本地路由未修复")
                  : cursorHarness.settings_applied ? t("本地已接管") : t("本地未接管")}
              </span>}
              {item.path === "/settings" && availableVersion && <span className={styles.menuIndicatorDot} aria-hidden="true" />}
            </NavLink>
          </div>}
        </VirtualList>
        <div className={styles.menuFooter}>
          <span className={styles.menuFooterLabel} title={t("关闭会结束 Cursor 及其残留的 Agent 进程")}>agent-control</span>
          <Switch
            checked={cursorHarness?.cursor_processes_running ?? false}
            disabled={busy || cursorBusy}
            label={t("Cursor 进程运行中")}
            tone="success"
            onChange={(running) => {
              if (running) void appStore.restartCursor();
              else void appStore.killCursorProcesses();
            }}
          />
        </div>
      </nav>
    </Card>
    <main className={styles.content}>
      <div className={styles.actionRegion}>
        <Card className={styles.actions}>
          <div ref={setLeftActionTarget} className={styles.pageActions} />
          {location.pathname !== "/" && location.pathname !== "/diagnostics" && <TooltipTrigger label={t("刷新")}><button className={controls.iconButton} aria-label={t("刷新")} disabled={busy} onClick={() => void appStore.refresh()}>
            <Icon className={busy ? controls.spin : ""} icon={refreshIcon} size="1.1em" />
          </button></TooltipTrigger>}
          <div ref={setRightActionTarget} className={styles.pageActions} />
        </Card>
      </div>
      <PageActionsTarget.Provider value={{ left: leftActionTarget, right: rightActionTarget }}>
        <KeepAliveRouteOutlet
          activeCacheKey={location.pathname}
          include={keptAlivePages}
          max={keptAlivePages.length}
          enableActivity
          containerClassName={styles.keepAliveContainer}
          cacheNodeClassName={styles.keepAlivePage}
        />
      </PageActionsTarget.Provider>
    </main>
  </PageLayout>;
}
