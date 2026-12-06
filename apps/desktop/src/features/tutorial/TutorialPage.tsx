import { PageContent } from "../../shell/layout/PageContent";
import { TitledCard } from "../../shared/ui/TitledCard";
import styles from "./TutorialPage.module.scss";

function Steps({ items }: { items: string[] }) {
  return <ol className={styles.steps}>{items.map((item) => <li key={item}>{item}</li>)}</ol>;
}

export function TutorialPage() {
  const content = <div className={styles.page}>
    <TitledCard title={t("安装与首次启动")}>
      <Steps items={[
        t("下载并运行 agent-control 可执行文件，桌面窗口会同时启动本地服务。"),
        t("所有数据保存在用户目录的 grok-build-db 目录中，首次启动会创建新数据库。"),
      ]} />
    </TitledCard>
    <TitledCard title={t("安装 CA 证书（必需）")}>
      <Steps items={[
        t("打开「Cursor」页面，点击「初始化 CA」。"),
        t("点击「打开终端」，把自动复制的安装命令粘贴到终端并执行。"),
        t("按提示输入系统密码，等待证书安装完成。"),
        t("回到 agent-control，CA 状态应显示为 Ready，然后开启本地接管。"),
        t("完全退出并重新启动 Cursor，新开一个对话后再选择模型。"),
      ]} />
      <p className={styles.note}>{t("CA 未安装或被系统更新移除时，Cursor 的推理请求会直连官方，表现为「Unknown model ID」或 Auto 使用官方额度。")}</p>
    </TitledCard>
    <TitledCard title={t("HTTP 协议说明")}>
      <Steps items={[
        t("结论：Cursor 网络协议选择默认的 2.0 即可，不要手动改为 1.0 或 1.1。"),
        t("协议由本地服务的 GetServerConfig 决定：Cursor 自动用 HTTP/2 连接本地 Agent；只有本地监听不可用时服务端才回退到 HTTP/1.1 SSE。"),
        t("Cursor 的两个协议开关 cursor.general.disableHttp2 和 cursor.general.disableHttp1SSE 都必须保持默认 false。打开它们会让 Agent 绕过本地后端，直接报 Unknown model ID。"),
        t("http.proxy 必须保持 http://127.0.0.1:17659，http.proxySupport 必须保持 on；这两项由 grok-build 自动写入，不要手动修改。"),
        t("出现 Unknown model ID 时：完全退出 Cursor（不是关闭窗口）再启动，不要切换协议。"),
      ]} />
    </TitledCard>
    <TitledCard title={t("配置模型")}>
      <Steps items={[
        t("在「Cursor」页面点击添加模型，选择 OpenAI 或 Anthropic 类型。"),
        t("填写服务地址、API Key 和模型名称；OpenAI 类型建议使用 Responses API。"),
        t("点击「测试」确认连通后保存，再在 Cursor 对话中手动选择该模型。"),
      ]} />
    </TitledCard>
    <TitledCard title={t("Auto 路由")}>
      <Steps items={[
        t("开启「Auto 使用自定义模型」后，Cursor 选择器顶部的 Auto 会解析到你的模型。"),
        t("默认路由：Auto 固定使用所选默认模型。"),
        t("智能路由：为模型标注快速、均衡、推理档位，服务端按问题复杂度选择对应档位。"),
      ]} />
    </TitledCard>
    <TitledCard title={t("TAB 补全")}>
      <Steps items={[
        t("TAB 设置只有两种：直连和 FIM 自定义。"),
        t("直连：TAB 请求原样交给 Cursor 官方服务，使用当前 Cursor 账号。"),
        t("FIM 自定义：本地服务接管 TAB，把光标前后的代码作为 prompt 和 suffix，调用你配置的 completions 服务。"),
        t("默认 FIM 为 DeepSeek：地址 https://api.deepseek.com/beta，模型 deepseek-flash，填入你自己的 API Key。"),
        t("其他 OpenAI 兼容服务填写基础地址、模型和 Key；请求路径固定追加 /completions。"),
        t("修改后完全退出并重启 Cursor，新开对话，在编辑器中正常输入即可看到底部补全。"),
      ]} />
    </TitledCard>
    <TitledCard title={t("更新与镜像")}>
      <Steps items={[
        t("更新从本项目 GitHub Releases 获取，可在系统设置中检查更新。"),
        t("网络不佳时可选择 ghproxy.net 或 gh-proxy.com 镜像。"),
        t("需要停止自动更新时打开「暂停更新」，或运行 grok-build --updates-paused；恢复使用 --updates-resume。"),
      ]} />
    </TitledCard>
    <TitledCard title={t("数据与卸载")}>
      <Steps items={[
        t("模型配置、调用记录和会话数据全部保存在 grok-build-db 目录。"),
        t("完全退出程序后删除该目录即可清空全部数据；删除可执行文件即完成卸载。"),
      ]} />
    </TitledCard>
  </div>;

  return <PageContent title={t("使用教程")} sections={[{ key: "tutorial", estimatedHeight: 1200, content }]} />;
}
