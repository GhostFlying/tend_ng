import { describe, it, expect } from "vitest";
import { traceSteps, groupCalls } from "./runProgress";
const read = (id: number, output = "") => ({
  type: "traceCall",
  tool: "exec",
  input: `text(await tools.write_stdin({session_id:${id},chars:"",yield_time_ms:1000}))`,
  output,
});
describe("inline run progress", () => {
  it("keeps public progress in order and associates only its subsequent calls", () => {
    const steps = traceSteps([
      { type: "userMessage", text: "initial context" },
      { type: "reasoning", content: ["private"] },
      read(1),
      {
        type: "agentMessage",
        text: "**核对 CQ**\n详情",
        timestamp: "2026-12-02T08:10:40Z",
      },
      read(2),
    ]);
    expect(steps.map((s) => s.title)).toEqual(["执行工具", "核对 CQ"]);
    expect(steps[1].at).toBe(Date.parse("2026-12-02T08:10:40Z"));
    expect(steps.map((s) => s.calls.length)).toEqual([1, 1]);
  });
  it("ignores an exact silent final without hiding earlier commentary", () => {
    const silent = { type: "agentMessage", text: " \n<silent/>\t " };
    expect(traceSteps([silent])).toEqual([]);
    const steps = traceSteps([
      { type: "agentMessage", text: "Checking the result" },
      silent,
      read(2),
      { type: "agentMessage", text: "Not silent: <silent/>" },
    ]);
    expect(steps.map((step) => step.body)).toEqual([
      "Checking the result",
      "Not silent: <silent/>",
    ]);
    expect(steps[0].calls).toHaveLength(1);
  });
  it("groups pure reads of one process and keeps failures separate", () => {
    const steps = traceSteps([
      read(1),
      read(1),
      read(2),
      read(2, "Process exited with code 1"),
      read(2),
    ]);
    expect(groupCalls(steps[0].calls).map((g) => g.length)).toEqual([2, 1]);
    expect(steps[1].title).toContain("失败");
    expect(steps[2].calls).toHaveLength(1);
  });
  it("ties an outer wait to its immediately preceding PTY read by returned cell id", () => {
    const wait = (id: string) => ({
      type: "traceCall",
      tool: "wait",
      input: JSON.stringify({ cell_id: id }),
    });
    const [s] = traceSteps([
      read(7, "Script running with cell ID 30"),
      wait("30"),
      read(7),
      wait("different"),
    ]);
    expect(groupCalls(s.calls).map((g) => g.length)).toEqual([3, 1]);
  });
});
