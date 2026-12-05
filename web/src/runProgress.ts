import type { RolloutItem } from "./api";
import { markdownPreview } from "./markdownPreview";

export type TraceCall = {
  title: string;
  input: string;
  output: string;
  wait: string;
  at?: number;
  failed: boolean;
  returnedAt?: number;
};
export type TraceStep = {
  index: number;
  title: string;
  body?: string;
  at?: number;
  calls: TraceCall[];
};

function display(value: unknown): string {
  if (value == null) return "";
  return typeof value === "string" ? value : JSON.stringify(value, null, 2);
}
function time(item: RolloutItem) {
  const ms =
    typeof item.startedAtMs === "number"
      ? item.startedAtMs
      : typeof item.timestamp === "string"
        ? Date.parse(item.timestamp)
        : NaN;
  return Number.isFinite(new Date(ms).getTime()) ? ms : undefined;
}

function tool(item: RolloutItem): TraceCall {
  const name = display(item.tool ?? item.name ?? item.type);
  const input = display(
    item.input ??
      item.arguments ??
      item.command ??
      item.changes ??
      item.action ??
      item.query,
  );
  const output = display(
    item.output ??
      item.aggregatedOutput ??
      item.result ??
      item.error ??
      item.contentItems,
  );
  const failed =
    item.status === "failed" ||
    item.success === false ||
    item.error != null ||
    (typeof item.exitCode === "number" && item.exitCode !== 0) ||
    /Process exited with code [1-9]|"exit_code":\s*[1-9]|Script failed/.test(
      output,
    );
  let title = name,
    wait = "";
  // Only join pure reads of one PTY. Parallel jobs and reads that send input
  // are separate actions even if they mention the same session id.
  const read =
    /^(?:\/\/ @exec:[^\n]*\n\s*)?text\(await tools\.write_stdin\(\{\s*session_id:\s*(\d+),\s*chars:\s*""\s*,[^{}]*\}\)\)\s*;?\s*$/.exec(
      input.trim(),
    );
  if (read && name === "exec") {
    wait = "pty:" + read[1];
    title = "读取运行中的命令";
  } else if (name === "wait") {
    title = "等待工具返回";
    try {
      const id = JSON.parse(input).cell_id;
      if (typeof id === "string") wait = "cell:" + id;
    } catch {
      /* Older tools may have free-form input. */
    }
  } else if (
    name === "exec" ||
    name === "commandExecution" ||
    name === "exec_command"
  ) {
    const cmd =
      name === "exec"
        ? /\bcmd:\s*[`"']([^\n`"']+)/.exec(input)?.[1]
        : (item.command ?? input);
    const nested = /\btools\.([a-zA-Z0-9_]+)/.exec(input)?.[1];
    title = cmd ? "执行 " + String(cmd).slice(0, 110) : (nested ?? "执行工具");
  } else if (name === "fileChange") {
    title = "修改文件";
  }
  return {
    title,
    input,
    output,
    failed,
    wait,
    at: time(item),
    returnedAt: time({
      type: item.type,
      timestamp: item.returnedAt,
      startedAtMs: item.completedAtMs,
    }),
  };
}

export function traceSteps(items: RolloutItem[]) {
  const steps: TraceStep[] = [];
  let current: TraceStep | undefined;
  // Undated legacy items follow their preceding timed item in source order.
  let lastTime = 0;
  const ordered = items.map((item, index) => {
    lastTime = time(item) ?? lastTime;
    return { item, index, at: lastTime };
  });
  ordered.sort((a, b) => a.at - b.at || a.index - b.index);
  for (const { index, item } of ordered) {
    if (item.type === "agentMessage") {
      const body = display(item.text).trim();
      if (!body || body === "<silent/>") continue;
      current = {
        index,
        title: markdownPreview(body).slice(0, 100) || "Agent 进展",
        body,
        at: time(item),
        calls: [],
      };
      steps.push(current);
    } else if (
      [
        "traceCall",
        "commandExecution",
        "dynamicToolCall",
        "mcpToolCall",
        "fileChange",
        "webSearch",
        "collabAgentToolCall",
        "imageView",
        "imageGeneration",
      ].includes(item.type)
    ) {
      const call = tool(item);
      if (!current || call.failed) {
        current = {
          index,
          title: call.failed ? "调用失败 · " + call.title : "执行工具",
          at: call.at,
          calls: [],
        };
        steps.push(current);
      }
      current.calls.push(call);
      if (call.failed) current = undefined;
    }
  }
  return steps;
}

export function groupCalls(calls: TraceCall[]) {
  const groups: TraceCall[][] = [];
  let pendingCell: { id: string; process: string } | undefined;
  let previousWait = "";
  for (const call of calls) {
    const wait =
      pendingCell && call.wait === "cell:" + pendingCell.id
        ? pendingCell.process
        : call.wait;
    const pending = /^Script running with cell ID ([\w-]+)/.exec(call.output);
    pendingCell =
      pending && wait.startsWith("pty:")
        ? { id: pending[1], process: wait }
        : undefined;
    const last = groups.at(-1);
    if (
      wait &&
      !call.failed &&
      last &&
      previousWait === wait &&
      !last[0].failed
    )
      last.push(call);
    else groups.push([call]);
    previousWait = wait;
  }
  return groups;
}
