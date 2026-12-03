import { Notifications } from "./Notifications";

type IconName =
  | "chat"
  | "discussion"
  | "board"
  | "feishu"
  | "maintenance"
  | "agents"
  | "hosts"
  | "usage"
  | "more"
  | "notice"
  | "clock"
  | "bell"
  | "scan"
  | "left"
  | "right"
  | "link"
  | "plus";

export function NavIcon({ name }: { name: IconName }) {
  const shape = {
    plus: <path d="M10 4.5v11m-5.5-5.5h11" />,
    scan: (
      <path d="M17.2 5.5v4h-4M2.8 14.5v-4h4m10-2a6.4 6.4 0 0 0-11.1-3M3.3 12a6.4 6.4 0 0 0 11 2.8" />
    ),
    left: <path d="m12.5 4.5-5.5 5.5 5.5 5.5" />,
    right: <path d="m7.5 4.5 5.5 5.5-5.5 5.5" />,
    link: (
      <path d="m8 12 4-4m-3.4 6-1.6 1.6a3.3 3.3 0 0 1-4.7-4.7l3.4-3.4a3.3 3.3 0 0 1 4.7 0m-.8 5a3.3 3.3 0 0 0 4.7 0l3.4-3.4a3.3 3.3 0 0 0-4.7-4.7L11.4 6" />
    ),
    chat: <path d="M3.5 4.5h13v9h-8l-4.5 3v-3H3.5z" />,
    discussion: <path d="M3.5 4.5h13v9h-8l-4.5 3v-3H3.5zM7 8h6m-6 2.5h4" />,
    feishu: (
      <path d="m2.7 9 14.5-5.4-4.4 13.1-3.3-5-6.8-2.7Zm6.8 2.7 4.4-4.2" />
    ),
    maintenance: (
      <>
        <rect x="3.3" y="3.5" width="13.4" height="13" rx="2" />
        <path d="M5.6 10h2.3l1.4-3 2 6 1.2-3h1.9" />
      </>
    ),
    board: (
      <>
        <rect x="3.5" y="4.5" width="13" height="11" rx="1.5" />
        <path d="M8 5v10M12.25 5v10" />
      </>
    ),
    agents: (
      <>
        <circle cx="8" cy="6" r="2.5" />
        <path d="M2.8 17v-2a5.2 5.2 0 0 1 10.4 0v2M13 3.7a2.5 2.5 0 0 1 0 4.6m2 2a4.4 4.4 0 0 1 2.2 3.8V17" />
      </>
    ),
    hosts: (
      <>
        <rect x="3" y="3.8" width="14" height="5" rx="1.2" />
        <rect x="3" y="11.2" width="14" height="5" rx="1.2" />
      </>
    ),
    usage: <path d="M3.5 16.5h13m-11-3v-3m4.5 3V7m4.5 6.5v-10" />,
    more: (
      <>
        <circle cx="4.5" cy="10" r="1" />
        <circle cx="10" cy="10" r="1" />
        <circle cx="15.5" cy="10" r="1" />
      </>
    ),
    clock: (
      <>
        <circle cx="10" cy="10" r="7" />
        <path d="M10 5.5v4.8l3 1.7" />
      </>
    ),
    bell: (
      <path d="M4 13.5h12L14.4 11V7.5a4.4 4.4 0 0 0-8.8 0V11zm4.2 2.8a2 2 0 0 0 3.6 0" />
    ),
    notice: (
      <>
        <circle cx="10" cy="10" r="7" />
        <path d="M10 6.5v4m0 2.7v.3" />
      </>
    ),
  };
  return (
    <svg
      aria-hidden="true"
      viewBox="0 0 20 20"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.5"
      strokeLinejoin="round"
      strokeLinecap="round"
    >
      {shape[name]}
    </svg>
  );
}

export const resourceLinks = [
  { href: "/schedules", label: "定时任务", icon: "clock" },
  { href: "/agents", label: "Agent 列表", icon: "agents" },
  { href: "/hosts", label: "主机", icon: "hosts" },
  { href: "/token-usage", label: "Token 用量", icon: "usage" },
] as const;

export function PhoneNavigation({
  resource,
  board,
  discussions,
  feishu,
  maintenance,
  onCreateIssue,
}: {
  resource: boolean;
  board: boolean;
  discussions: boolean;
  feishu: boolean;
  maintenance: boolean;
  onCreateIssue: () => void;
}) {
  return (
    <nav className="phone-nav" aria-label="手机导航">
      <a
        className="phone-item"
        href="/"
        aria-current={
          !resource && !board && !discussions && !feishu && !maintenance
            ? "page"
            : undefined
        }
      >
        <NavIcon name="chat" />
        主对话
      </a>
      <a
        className="phone-item"
        href="/issues"
        aria-label="看板"
        aria-current={board ? "page" : undefined}
      >
        <NavIcon name="board" />
        Issues
      </a>
      <button
        type="button"
        className="phone-item phone-create-issue"
        aria-label="新建 Issue"
        onClick={onCreateIssue}
      >
        <NavIcon name="plus" />
        新建 Issue
      </button>
      <a
        className="phone-item"
        href="/discussions"
        aria-current={discussions ? "page" : undefined}
      >
        <NavIcon name="discussion" />
        讨论
      </a>
      <a
        className="phone-item"
        href="/feishu-suggestions"
        aria-current={feishu ? "page" : undefined}
      >
        <NavIcon name="feishu" />
        飞书建议
      </a>
      {!feishu && <Notifications mobileIcon={<NavIcon name="notice" />} />}
      <a
        className="phone-item"
        href="/more"
        aria-current={resource || maintenance ? "page" : undefined}
      >
        <NavIcon name="more" />
        更多
      </a>
    </nav>
  );
}

export function MoreResources({
  disconnect,
  ending,
}: {
  disconnect: () => void;
  ending: boolean;
}) {
  return (
    <main className="resource-page">
      <nav className="more-resources" aria-label="更多导航">
        <a href="/maintenance-suggestions">
          <NavIcon name="maintenance" />
          维护建议
        </a>
        {resourceLinks.map(({ href, label, icon }) => (
          <a key={href} href={href}>
            <NavIcon name={icon} />
            {label}
          </a>
        ))}
        <button type="button" onClick={disconnect} disabled={ending}>
          断开连接
        </button>
      </nav>
    </main>
  );
}
