export function preparationPhase(phase: unknown) {
  if (phase === "fetch") return "拉取";
  if (phase === "resolve") return "解析起点";
  if (phase === "checkout") return "检出";
}

export function preparingWorkspace(phase: unknown, repository: unknown) {
  const action = preparationPhase(phase);
  const repo = typeof repository === "string" ? repository : "";
  if (phase === "resolve" && repo) return `正在解析 ${repo} 的起点`;
  if (action) return `正在${action}${repo ? ` ${repo}` : ""}`;
  return repo ? `正在准备 ${repo} 的工作区` : "正在准备工作区";
}

export function preparationDuration(elapsed: unknown) {
  if (typeof elapsed !== "number" || !Number.isFinite(elapsed) || elapsed < 0)
    return;
  if (elapsed < 1000) return "不足 1 秒";
  const seconds = Math.floor(elapsed / 1000);
  if (seconds < 60) return `${seconds} 秒`;
  const minutes = Math.floor(seconds / 60);
  return minutes < 60
    ? `${minutes} 分 ${seconds % 60} 秒`
    : `${Math.floor(minutes / 60)} 小时 ${minutes % 60} 分`;
}
