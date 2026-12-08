import { describe, expect, it } from "vitest";
import { issueActivityHeading } from "./IssueActivityRow";
import {
  preparationDuration,
  preparingWorkspace,
} from "./workspacePreparation";

describe("workspace preparation", () => {
  it("does not infer a repository, phase, or duration", () => {
    expect(preparingWorkspace(null, undefined)).toBe("正在准备工作区");
    expect(preparingWorkspace("unknown", "repo")).toBe(
      "正在准备 repo 的工作区",
    );
    expect(preparingWorkspace("fetch", null)).toBe("正在拉取");
    for (const value of [undefined, null, "0", -1, NaN])
      expect(preparationDuration(value)).toBeUndefined();
    expect(preparationDuration(0)).toBe("不足 1 秒");
    expect(preparationDuration(65000)).toBe("1 分 5 秒");
  });

  it("shows a preparation failure even if its stage was not observed", () => {
    expect(
      issueActivityHeading({ type: "workspace_preparation", state: "failed" }),
    ).toBe("工作区准备失败");
  });
});
