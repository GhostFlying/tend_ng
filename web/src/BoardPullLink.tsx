import type { PullLink } from "./api";
import { pullRequestIcons } from "./primerPullRequestIcons";

const stateLabels = {
  open: "开启",
  draft: "草稿",
  merged: "已合并",
  closed: "已关闭",
  unknown: "待观测",
};

const ciSummaryLabels: Record<string, string> = {
  success: "通过",
  pending: "进行中",
  failure: "失败",
};

function pullState(pull: PullLink) {
  switch (pull.facts?.state) {
    case "open":
      return pull.facts.draft ? "draft" : "open";
    case "closed":
    case "merged":
      return pull.facts.state;
    default:
      return "unknown";
  }
}

export function BoardPullLink({
  pull,
  cancelled,
  waitingCi,
}: {
  pull: PullLink;
  cancelled: boolean;
  waitingCi: boolean;
}) {
  const number = `${pull.provider === "codebase" ? "!" : "#"}${pull.number}`;
  const state = pullState(pull);
  const label = [`${pull.repository} ${number}`];
  if (!cancelled) {
    if (pull.observation_error) {
      if (state !== "unknown") label.push(`上次：${stateLabels[state]}`);
      label.push("暂不可观测");
    } else {
      label.push(stateLabels[state]);
    }
    if (waitingCi) {
      label.push("等待 CI");
      const summary = pull.facts?.ci && ciSummaryLabels[pull.facts.ci];
      if (summary)
        label.push(
          `${pull.observation_error ? "上次" : ""}CI 汇总：${summary}`,
        );
    }
  }
  const description = label.join(" · ");
  return (
    <a
      className="board-pull-link"
      href={pull.url}
      target="_blank"
      rel="noreferrer"
      aria-label={description}
      title={description}
    >
      <svg
        width="16"
        height="16"
        viewBox="0 0 16 16"
        fill="currentColor"
        aria-hidden="true"
        data-status={cancelled || pull.observation_error ? "neutral" : state}
      >
        <path
          d={
            pullRequestIcons[
              cancelled ? "open" : pull.observation_error ? "unknown" : state
            ]
          }
        />
      </svg>
      {number}
      {waitingCi && !cancelled && (
        <span className="board-pull-ci" aria-hidden="true">
          <svg
            width="12"
            height="12"
            viewBox="0 0 16 16"
            fill="none"
            stroke="currentColor"
            strokeWidth="1.6"
          >
            <circle cx="8" cy="8" r="6" />
            <path d="M8 4v4l2.5 1.5" />
          </svg>
          CI
        </span>
      )}
    </a>
  );
}
