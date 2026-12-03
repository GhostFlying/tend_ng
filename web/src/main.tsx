import { lazy, Suspense, useCallback, useEffect, useState } from "react";
import type { FormEvent, MouseEvent } from "react";
import { createRoot } from "react-dom/client";
import { issueLink } from "./api";
import type { IssueOverviewData } from "./api";
import { allowsWebLogin } from "./webSession";
import { useWebSession } from "./useWebSession";
import { createBoardMemory } from "./boardBrowse";
import { Chat } from "./Chat";
import { DiscussionStart } from "./DiscussionStart";
import { CreateIssueComposer } from "./CreateIssueComposer";
import { Notifications } from "./Notifications";
import { issuePath, navigate, pageLink, usePageURL } from "./navigation";
import { Agents, Hosts } from "./Resources";
import {
  MoreResources,
  NavIcon,
  PhoneNavigation,
  resourceLinks,
} from "./ResourceNavigation";
import "./style.css";
import "./issue-detail.css";

const Schedules = lazy(() =>
  import("./Schedules").then(({ Schedules }) => ({ default: Schedules })),
);
const IssueBoard = lazy(() =>
  import("./IssueBoard").then(({ IssueBoard }) => ({ default: IssueBoard })),
);

const IssueDetail = lazy(() =>
  import("./IssueDetail").then(({ IssueDetail }) => ({ default: IssueDetail })),
);

const GlobalTokenUsage = lazy(() =>
  import("./GlobalTokenUsage").then(({ GlobalTokenUsage }) => ({
    default: GlobalTokenUsage,
  })),
);

const FeishuSuggestions = lazy(() =>
  import("./FeishuSuggestions").then(({ FeishuSuggestions }) => ({
    default: FeishuSuggestions,
  })),
);

const MaintenanceSuggestions = lazy(() =>
  import("./MaintenanceSuggestions").then(({ MaintenanceSuggestions }) => ({
    default: MaintenanceSuggestions,
  })),
);

const DiscussionSidebar = lazy(() =>
  import("./Discussions").then(({ DiscussionSidebar }) => ({
    default: DiscussionSidebar,
  })),
);
const DiscussionPage = lazy(() =>
  import("./Discussions").then(({ DiscussionPage }) => ({
    default: DiscussionPage,
  })),
);

type IssueNavigation = {
  route: string;
  id: string;
  shortNumber?: number;
  title: string;
};

function followPageLink(event: MouseEvent<HTMLDivElement>) {
  if (
    event.defaultPrevented ||
    event.button !== 0 ||
    event.metaKey ||
    event.ctrlKey ||
    event.shiftKey ||
    event.altKey ||
    !(event.target instanceof Element)
  )
    return;
  const anchor = event.target.closest("a");
  if (!(anchor instanceof HTMLAnchorElement)) return;
  const href = pageLink(anchor);
  if (!href) return;
  event.preventDefault();
  navigate(href);
}

function Connect({
  notice,
  onConnect,
}: {
  notice: string;
  onConnect: (token: string, remember: boolean) => Promise<void>;
}) {
  const [token, setToken] = useState("");
  const canRemember = window.location.protocol === "https:";
  const [remember, setRemember] = useState(false);
  const [checking, setChecking] = useState(false);
  const [error, setError] = useState("");

  async function connect(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const value = token.trim();
    if (!value || checking) return;
    setError("");
    setChecking(true);
    try {
      await onConnect(value, canRemember && remember);
      setToken("");
    } catch (error) {
      if (error instanceof DOMException && error.name === "AbortError") {
        setToken("");
        setError("另一标签已退出，请重新连接 Tend。");
      } else {
        setError(error instanceof Error ? error.message : "暂时无法连接 Tend");
      }
    } finally {
      setChecking(false);
    }
  }

  return (
    <main className="lane connect">
      <h1>连接 Tend</h1>
      <form onSubmit={connect} className="connect-form">
        <label htmlFor="token">访问令牌</label>
        <input
          id="token"
          type="password"
          autoComplete="off"
          value={token}
          required
          onChange={(event) => setToken(event.target.value)}
        />
        <label className="remember-browser">
          <input
            type="checkbox"
            checked={remember}
            disabled={!canRemember || checking}
            aria-describedby="remember-hint"
            onChange={(event) => setRemember(event.target.checked)}
          />
          记住此浏览器（30 天）
        </label>
        <p id="remember-hint" className="session-hint">
          {canRemember
            ? "不勾选时，仅在本次浏览器会话内有效，最长 12 小时。"
            : "关闭并重新打开浏览器后保留登录，需要 HTTPS。本机 HTTP 会话最长 12 小时。"}
        </p>
        <button type="submit" className="primary" disabled={checking}>
          {checking ? "正在连接…" : "连接"}
        </button>
      </form>
      {(error || notice) && (
        <p className="error" role="alert">
          {error || notice}
        </p>
      )}
    </main>
  );
}

function App() {
  const { state, notice, ending, connect, disconnect } = useWebSession();
  const [reachable, setReachable] = useState<boolean | null>(null);
  const [creatingIssue, setCreatingIssue] = useState(false);
  const [issueNavigation, setIssueNavigation] =
    useState<IssueNavigation | null>(null);
  const connected = state === "connected";
  const [boardMemory] = useState(createBoardMemory);
  useEffect(() => {
    if (!connected) boardMemory.reset();
  }, [boardMemory, connected]);
  const { pathname: path, search, searchParams: query } = usePageURL();
  const page = path === "/agents" ? path : path + search;
  const board = path === "/issues";
  const discussions = path === "/discussions";
  const feishu = path === "/feishu-suggestions";
  const maintenance = path === "/maintenance-suggestions";
  const feishuLink = (
    <a href="/feishu-suggestions" aria-current={feishu ? "page" : undefined}>
      <NavIcon name="feishu" />
      <span>飞书建议</span>
    </a>
  );
  const resourceTitle =
    path === "/schedules"
      ? "定时任务"
      : path === "/agents"
        ? "Agent 列表"
        : path === "/hosts"
          ? "执行主机"
          : path === "/token-usage"
            ? "Token 用量"
            : path === "/more"
              ? "更多"
              : "";
  const chatQuery = query.get("chat") ?? "";
  const archivedDiscussions = query.get("archived") === "true";
  const chatId = /^[a-zA-Z0-9_-]{1,128}$/.test(chatQuery) ? chatQuery : "main";
  const discussionChat = chatId !== "main" ? chatId : null;
  const issueRoute = issuePath.exec(path);
  const issue = issueRoute ? decodeURIComponent(issueRoute[1]) : undefined;
  const navigation =
    issue && issueNavigation?.route === issue ? issueNavigation : null;
  const issueNumber =
    navigation?.shortNumber?.toString() ??
    issue?.match(/^#?([1-9][0-9]*)$/)?.[1];
  const issueDestination = issue
    ? issueLink(
        navigation?.id ?? issue,
        navigation?.shortNumber ??
          (issueNumber ? Number(issueNumber) : undefined),
      )
    : undefined;
  const issueLabel = issueNumber
    ? `#${issueNumber}${navigation?.title ? ` ${navigation.title}` : ""}`
    : (navigation?.title ?? "Issue 详情");

  const rememberIssueOverview = useCallback(
    (overview: IssueOverviewData) => {
      if (!issue) return;
      setIssueNavigation((current) =>
        current?.route === issue &&
        current.id === overview.id &&
        current.shortNumber === overview.short_number &&
        current.title === overview.title
          ? current
          : {
              route: issue,
              id: overview.id,
              shortNumber: overview.short_number,
              title: overview.title,
            },
      );
    },
    [issue],
  );

  async function handleConnect(token: string, remember: boolean) {
    await connect(token, remember);
    setReachable(true);
  }

  return (
    <div
      className={connected ? "app connected" : "app"}
      data-feishu={connected && feishu ? true : undefined}
      onClick={followPageLink}
    >
      {connected && (
        <aside className="sidebar">
          <div className="brand">
            <span className="brand-mark" aria-hidden="true">
              t
            </span>
            <strong>tend</strong>
            <span
              role="status"
              className="connection"
              data-online={reachable === true}
            >
              {reachable === null
                ? "连接中"
                : reachable
                  ? "已连接"
                  : "连接中断"}
            </span>
          </div>
          <nav aria-label="主导航">
            <a
              href="/"
              aria-current={
                issue ||
                board ||
                discussions ||
                feishu ||
                maintenance ||
                resourceTitle
                  ? undefined
                  : "page"
              }
              aria-label="主对话"
            >
              <NavIcon name="chat" />
              <span>主对话</span>
            </a>
            <div>
              <div className="discussion-nav-row">
                <a
                  href="/discussions"
                  aria-current={
                    discussions && !discussionChat ? "page" : undefined
                  }
                  aria-label="讨论"
                >
                  <NavIcon name="discussion" />
                  <span>讨论</span>
                </a>
                {!feishu && <DiscussionStart sidebar />}
              </div>
              {discussions && (
                <Suspense fallback={null}>
                  <DiscussionSidebar
                    key={discussionChat}
                    chat={discussionChat}
                  />
                </Suspense>
              )}
            </div>
            {feishu && feishuLink}
            <a
              href="/issues"
              aria-current={board || issue ? "page" : undefined}
              aria-label="看板"
            >
              <NavIcon name="board" />
              <span>看板</span>
            </a>
            <button
              type="button"
              className="create-issue-nav"
              onClick={() => setCreatingIssue(true)}
              aria-label="新建 Issue"
            >
              <NavIcon name="plus" />
              <span>新建 Issue</span>
            </button>

            {!feishu && feishuLink}
            {feishu && (
              <div className="fs-rail-notice">
                <Notifications mobileIcon={<NavIcon name="bell" />} />
              </div>
            )}
            <a
              href="/maintenance-suggestions"
              aria-current={maintenance ? "page" : undefined}
            >
              <NavIcon name="maintenance" />
              <span>维护建议</span>
            </a>
            <div className="resource-nav">
              <h2>资源</h2>
              {resourceLinks.map(({ href, label, icon }) => (
                <a
                  key={href}
                  href={href}
                  aria-label={label}
                  aria-current={path === href ? "page" : undefined}
                >
                  <NavIcon name={icon} />
                  <span>{label}</span>
                </a>
              ))}
            </div>
          </nav>
        </aside>
      )}
      <div className="content" data-issue={!!issue}>
        {!(connected && feishu) && (
          <header
            className={
              connected && resourceTitle ? "header resource-header" : "header"
            }
            data-resource={
              connected && resourceTitle ? path.slice(1) : undefined
            }
          >
            {connected && issue ? (
              <nav className="issue-crumb" aria-label="当前位置">
                <a href="/issues" className="text-button">
                  返回看板
                </a>
                <span aria-hidden="true">/</span>
                <a
                  href={issueDestination}
                  className="issue-crumb-current"
                  aria-label={issueLabel}
                  title={issueLabel}
                >
                  <span className="issue-crumb-number">
                    {issueNumber ? `#${issueNumber}` : "Issue"}
                  </span>
                  <span className="issue-crumb-title">
                    {navigation?.title ?? (issueNumber ? "" : "详情")}
                  </span>
                </a>
              </nav>
            ) : (
              <h1>
                {(connected &&
                  (resourceTitle ||
                    (board && "Issue 看板") ||
                    (discussions && "讨论") ||
                    (maintenance && "维护建议"))) ||
                  "Tend"}
              </h1>
            )}
            {connected && board && (
              <button
                type="button"
                className="primary create-issue-entry"
                onClick={() => setCreatingIssue(true)}
              >
                <NavIcon name="plus" /> 新建 Issue
              </button>
            )}
            {connected && !resourceTitle && (
              <div className="header-actions">
                <Notifications key={page} />
                <button
                  type="button"
                  className="text-button"
                  disabled={ending}
                  onClick={() => void disconnect()}
                >
                  断开连接
                </button>
              </div>
            )}
          </header>
        )}
        {connected && notice && (
          <p className="session-notice" role="status">
            {notice}
          </p>
        )}
        {connected ? (
          board ? (
            <Suspense
              fallback={
                <main className="board" role="status">
                  正在读取看板…
                </main>
              }
            >
              <IssueBoard memory={boardMemory} onReachable={setReachable} />
            </Suspense>
          ) : issue ? (
            <Suspense
              fallback={
                <main className="lane chat" role="status">
                  正在读取 Issue 详情…
                </main>
              }
            >
              <IssueDetail
                key={`${issue}:${chatId}`}
                issue={issue}
                chatId={chatId}
                onReachable={setReachable}
                onOverview={rememberIssueOverview}
              />
            </Suspense>
          ) : discussions ? (
            <Suspense
              fallback={
                <main className="lane chat" role="status">
                  正在读取讨论…
                </main>
              }
            >
              <DiscussionPage
                chat={discussionChat}
                archived={archivedDiscussions}
                onReachable={setReachable}
              />
            </Suspense>
          ) : feishu ? (
            <Suspense
              fallback={<main className="resource-page" aria-busy="true" />}
            >
              <FeishuSuggestions
                selected={query.get("chat")}
                selectedItem={query.get("item")}
                selectedRevision={query.get("revision")}
                legacy={query.has("id") && !query.has("chat")}
                onReachable={setReachable}
                ending={ending}
                onDisconnect={() => void disconnect()}
              />
            </Suspense>
          ) : maintenance ? (
            <Suspense
              fallback={<main className="resource-page" aria-busy="true" />}
            >
              <MaintenanceSuggestions
                search={search}
                onReachable={setReachable}
              />
            </Suspense>
          ) : path === "/schedules" ? (
            <Suspense fallback={<main aria-busy="true" />}>
              <Schedules />
            </Suspense>
          ) : path === "/agents" ? (
            <Agents onReachable={setReachable} />
          ) : path === "/hosts" ? (
            <Hosts onReachable={setReachable} />
          ) : path === "/token-usage" ? (
            <Suspense
              fallback={<main className="resource-page" aria-busy="true" />}
            >
              <GlobalTokenUsage onReachable={setReachable} />
            </Suspense>
          ) : path === "/more" ? (
            <MoreResources
              disconnect={() => void disconnect()}
              ending={ending}
            />
          ) : (
            <Chat key={chatId} chatId={chatId} onReachable={setReachable} />
          )
        ) : state === "checking" ? (
          <main className="lane connect" role="status">
            正在检查登录状态…
          </main>
        ) : (
          <Connect notice={notice} onConnect={handleConnect} />
        )}
        {connected && (
          <PhoneNavigation
            key={page}
            resource={!!resourceTitle}
            board={board || !!issue}
            discussions={discussions}
            feishu={feishu}
            maintenance={maintenance}
            onCreateIssue={() => setCreatingIssue(true)}
          />
        )}
      </div>
      {connected && (
        <CreateIssueComposer
          open={creatingIssue}
          onClose={() => setCreatingIssue(false)}
        />
      )}
    </div>
  );
}

function HttpsRequired() {
  return (
    <div className="app">
      <div className="content">
        <header className="header">
          <h1>Tend</h1>
        </header>
        <main className="lane connect">
          <h1>请使用 HTTPS 登录 Tend</h1>
          <p className="session-hint">
            当前是远端 HTTP 地址。请打开已配置的 HTTPS 地址后再输入访问令牌。
          </p>
        </main>
      </div>
    </div>
  );
}

createRoot(document.getElementById("root")!).render(
  allowsWebLogin(location) ? <App /> : <HttpsRequired />,
);
