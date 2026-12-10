import { useEffect, useMemo, useRef, useState } from "react";
import {
  artifactUnavailableText,
  chatLink,
  closeIssue,
  download,
  issueLink,
  issueStageLabels,
  issueTitle,
  markdownPreviewLimit,
  readArtifactMarkdown,
  readIssueOverview,
} from "./api";
import { PullAssociation, pullSectionTitle } from "./PullAssociation";
import type {
  Artifact,
  IssueCloseAvailability,
  IssueDelivery,
  IssueDeliveryReport,
  IssueGroupStatus,
  IssueOverviewData,
  IssueProposal,
  ProposalVersion,
} from "./api";
import { AgentName } from "./AgentName";
import {
  AgentPreviewRosterContext,
  indexAgentPreviewRoster,
} from "./agentPreviewRoster";
import { ArtifactGallery } from "./ArtifactGallery";
import { ArtifactImage, isImageArtifactName } from "./ArtifactImage";
import { Chat } from "./Chat";
import { ChatLineTime, useTimeRow } from "./chatTime";
import { IssueAttention } from "./IssueAttention";
import { IssueGroupEntry } from "./IssueGroupEntry";
import { ScheduleList } from "./Schedules";
import { IssueTitleTimeline } from "./IssueTitleTimeline";
import { IssueTokenUsage } from "./IssueTokenUsage";
import { Markdown } from "./Markdown";
import { DecisionTime, ProposalApproval } from "./ProposalApproval";

function Objective({ text }: { text: string }) {
  const preview = Array.from(text.trim().replace(/\s+/g, " "));
  if (preview.length <= 140) return <p className="issue-objective">{text}</p>;
  return (
    <details className="issue-objective">
      <summary>
        <span className="issue-objective-preview">
          {preview.slice(0, 140).join("")}…
        </span>
        <span className="text-button issue-objective-expand">完整目标</span>
      </summary>
      <p>{text}</p>
    </details>
  );
}

function Delivery({
  file,
  proposal,
  referenceArtifacts,
}: {
  file: IssueDelivery;
  proposal?: boolean;
  referenceArtifacts?: readonly Artifact[];
}) {
  const [downloading, setDownloading] = useState(false);
  const [downloadError, setDownloadError] = useState("");
  const [opened, setOpened] = useState(false);
  const [body, setBody] = useState<{ text: string } | { error: string }>();
  const { id } = file;
  const image = isImageArtifactName(file.name);
  const html = /\.html?$/i.test(file.name);
  const markdown = /\.(md|markdown)$/i.test(file.name);
  const canPreview =
    markdown && file.available && file.bytes <= markdownPreviewLimit;

  useEffect(() => {
    if (!opened || !canPreview) return;
    const controller = new AbortController();
    void readArtifactMarkdown(id, controller.signal).then(
      (text) => {
        if (!controller.signal.aborted) setBody({ text });
      },
      (error: unknown) => {
        if (!controller.signal.aborted)
          setBody({
            error: error instanceof Error ? error.message : "暂时无法预览",
          });
      },
    );
    return () => controller.abort();
    // The report is polled. An immutable original doesn't need re-reading
    // when only the enclosing report object has changed.
  }, [id, opened, canPreview]);

  async function saveFile() {
    setDownloadError("");
    setDownloading(true);
    try {
      await download(file);
    } catch (error) {
      setDownloadError(
        error instanceof Error ? error.message : "文件暂不可下载",
      );
    } finally {
      setDownloading(false);
    }
  }

  const source = file.source;
  return (
    <li className="delivery-file">
      <div className="delivery-file-heading">
        <strong>{file.name}</strong>
        {proposal && (
          <span className="detail-muted proposal-size">
            {file.bytes < 1024
              ? `${file.bytes} B`
              : `${(file.bytes / 1024).toFixed(1)} KiB`}
          </span>
        )}
        <span className="delivery-kind">
          {image ? "图片" : html ? "HTML 文件" : markdown ? "Markdown" : "附件"}
        </span>
      </div>
      {image && <ArtifactImage file={file} />}
      <div className="delivery-file-actions">
        <button
          className="download"
          type="button"
          disabled={!file.available || downloading}
          onClick={() => void saveFile()}
        >
          {!file.available
            ? "文件暂不可下载"
            : downloading
              ? "正在下载…"
              : image
                ? "下载原图"
                : html
                  ? "下载 HTML"
                  : "下载文件"}
        </button>
        {source ? (
          <a href={issueLink(source.issue.id, source.issue.short_number)}>
            查看来源 {issueTitle(source.issue.title, source.issue.short_number)}
          </a>
        ) : (
          file.issue_title
        )}
      </div>
      {source && (
        <details className="delivery-identity">
          <summary>交付来源</summary>
          <dl>
            <div>
              <dt>Task</dt>
              <dd>
                <code>{source.task_id}</code>
              </dd>
            </div>
            <div>
              <dt>交付 ID</dt>
              <dd>
                <code>{file.id}</code>
              </dd>
            </div>
          </dl>
        </details>
      )}
      {downloadError && (
        <p className="error" role="alert">
          {downloadError}
        </p>
      )}
      {canPreview && (
        <details
          className="delivery-preview"
          onToggle={(event) => {
            if (event.currentTarget.open) setOpened(true);
          }}
        >
          <summary>展开预览</summary>
          {!body ? (
            <p role="status">正在读取原件…</p>
          ) : "error" in body ? (
            <p className="error" role="alert">
              {body.error}。
              {body.error !== artifactUnavailableText && "可下载文件。"}
            </p>
          ) : (
            <Markdown text={body.text} artifacts={referenceArtifacts} />
          )}
        </details>
      )}
      {markdown && file.bytes > markdownPreviewLimit && (
        <p className="detail-muted">
          文件超出页内预览大小{file.available ? "，可下载文件阅读。" : "。"}
        </p>
      )}
    </li>
  );
}

function CandidateReport({
  candidate,
  chat,
}: {
  candidate: ProposalVersion;
  chat?: string;
}) {
  return (
    <article
      className="proposal-report"
      id={candidate.message_id ? `message-${candidate.message_id}` : undefined}
    >
      <div className="proposal-report-title">
        <h3>{candidate.title}</h3>
        <span className="proposal-version">v{candidate.version}</span>
      </div>
      <ul className="proposal-highlights">
        {candidate.highlights.map((highlight, index) => (
          <li key={index}>{highlight}</li>
        ))}
      </ul>
      <ul className="delivery-files" aria-label="报告附件">
        <Delivery
          key={candidate.artifact.id}
          file={candidate.artifact}
          proposal
          referenceArtifacts={[
            candidate.artifact,
            ...candidate.other_artifacts,
          ]}
        />
        {candidate.other_artifacts.map((file) => (
          <Delivery
            key={file.id}
            file={file}
            referenceArtifacts={[
              candidate.artifact,
              ...candidate.other_artifacts,
            ]}
          />
        ))}
      </ul>
      {chat && candidate.message_id && (
        <a
          className="proposal-source"
          href={chatLink(chat, candidate.message_id)}
        >
          查看原报告消息
        </a>
      )}
    </article>
  );
}

function ProposalReport({
  proposal,
  chat,
  selected,
  directOrigin,
  inlineApproval,
  onRefresh,
}: {
  proposal: IssueProposal;
  chat: string;
  selected: boolean;
  directOrigin?: boolean;
  inlineApproval: boolean;
  onRefresh: () => void;
}) {
  const [current, ...history] = proposal.versions;
  if (!current) return null;
  return (
    <section className="detail-section proposal-section">
      <div className="detail-section-heading">
        <h2>{selected ? "当前报告" : "独立方案报告"}</h2>
        <span>
          <DecisionTime time={current.updated_at} /> 更新
        </span>
      </div>
      <CandidateReport
        key={current.version}
        candidate={current}
        chat={directOrigin ? undefined : chat}
      />
      {(inlineApproval || (!selected && proposal.status.decision)) && (
        <ProposalApproval
          key={current.version}
          chat={chat}
          attention={proposal.attention_id}
          status={proposal.status}
          inIssue
          onRefresh={onRefresh}
        />
      )}
      {history.length > 0 && (
        <details className="proposal-history">
          <summary>版本历史 ({history.length})</summary>
          {history.map((candidate) => (
            <details key={candidate.version}>
              <summary>
                {candidate.title} · v{candidate.version} ·{" "}
                <DecisionTime time={candidate.updated_at} />
              </summary>
              <CandidateReport
                candidate={candidate}
                chat={directOrigin ? undefined : chat}
              />
            </details>
          ))}
        </details>
      )}
    </section>
  );
}

function ReportArticle({
  report,
  chat,
}: {
  report: IssueDeliveryReport;
  chat?: string;
}) {
  const history = report.history ?? [];
  const inline = report.report_id === report.message_id;
  const timeRowId = `report:${report.message_id}`;
  const timeRow = useTimeRow(timeRowId);
  const imageArtifacts = report.artifacts.filter((file) =>
    isImageArtifactName(file.name),
  );
  const gallery = imageArtifacts.length > 1;
  const listedArtifacts = gallery
    ? report.artifacts.filter((file) => !isImageArtifactName(file.name))
    : report.artifacts;
  return (
    <article
      id={inline ? undefined : `message-${report.message_id}`}
      className="delivery-report"
      {...timeRow}
    >
      <div className="delivery-report-heading">
        {inline ? (
          <a href={`#message-${report.message_id}`}>查看讨论中的调查结论</a>
        ) : (
          <span>{chat ? "来自原对话的交付报告" : "交付报告"}</span>
        )}
        <ChatLineTime timestamp={report.created_at} row={timeRowId} />
        {chat && <a href={chatLink(chat, report.message_id)}>查看原报告消息</a>}
      </div>
      {!inline && <Markdown text={report.text} artifacts={report.artifacts} />}
      {gallery && (
        <div className="report-image-gallery">
          <ArtifactGallery
            items={imageArtifacts.map((file) => ({ file }))}
            anchors={false}
            label="报告图片"
          />
        </div>
      )}
      {listedArtifacts.length > 0 && (
        <ul className="delivery-files" aria-label="报告附件">
          {listedArtifacts.map((file) => (
            <Delivery
              key={file.id}
              file={file}
              referenceArtifacts={report.artifacts}
            />
          ))}
        </ul>
      )}
      {history.length > 0 && (
        <details className="delivery-history">
          <summary>版本历史 ({history.length})</summary>
          {history.map((version) => (
            <ReportArticle
              key={version.message_id}
              report={version}
              chat={chat}
            />
          ))}
        </details>
      )}
    </article>
  );
}

function DeliveredReports({
  reports,
  chat,
}: {
  reports: IssueDeliveryReport[];
  chat?: string;
}) {
  if (!reports.length) {
    return <p className="detail-empty">暂无正式报告。下方查看留言和附件。</p>;
  }
  return reports.map((report) => (
    <ReportArticle key={report.message_id} report={report} chat={chat} />
  ));
}

function IssueSummary({
  data,
  wide,
  onRefresh,
  onGroupAccepted,
}: {
  data: IssueOverviewData;
  wide: boolean;
  onRefresh: () => void;
  onGroupAccepted: (receipt: IssueGroupStatus) => void;
}) {
  const reports = data.reports ?? [];
  const reportChat = data.direct_origin ? undefined : data.chat_id;
  const decisions = data.decisions ?? [];
  const proposals = data.proposals ?? [];
  const pending = proposals.filter(({ status }) => !status.decision);
  const current =
    pending.length === 1
      ? pending[0]
      : proposals.length === 1
        ? proposals[0]
        : undefined;
  const ordered = current
    ? [current, ...proposals.filter((proposal) => proposal !== current)]
    : proposals;
  return (
    <>
      <header className="detail-heading">
        <div className="detail-kicker">
          {!proposals.length && (
            <span>
              ISSUE {data.short_number ? `#${data.short_number}` : ""}
            </span>
          )}
          <span className="detail-stage" data-stage={data.stage}>
            {overviewStage(data)}
          </span>
        </div>
        <h1>
          {proposals.length
            ? data.title
            : issueTitle(data.title, data.short_number)}
        </h1>
        <nav className="detail-jumps" aria-label="Issue 入口">
          {!data.direct_origin && (
            <a href={chatLink(data.chat_id, data.source_message_id)}>
              {proposals.length ? "查看原对话" : "查看原消息"}
            </a>
          )}
          {proposals.length === 0 && (
            <>
              <a href="#issue-discussion">跳到 Issue 动态</a>
              {wide && <a href="#issue-properties">工作属性</a>}
            </>
          )}
          {data.feishu_group && (
            <IssueGroupEntry
              issue={data.id}
              group={data.feishu_group}
              onAccepted={onGroupAccepted}
            />
          )}
        </nav>
        {!data.direct_origin && data.objective.trim() && (
          <Objective text={data.objective} />
        )}
        {data.title_history && (
          <IssueTitleTimeline
            key={data.id}
            issue={data.id}
            recent={data.title_history}
          />
        )}
      </header>
      {!!data.schedules?.length && (
        <section aria-label="定时任务">
          <h2>定时任务</h2>
          <ScheduleList items={data.schedules} />
        </section>
      )}
      {data.proposal_requires_chat ? (
        <div className="proposal-approval proposal-choices">
          <strong>待你决定</strong>
          <p>这里有多个尚未处理的决定。请在原对话逐项选择。</p>
          <ul>
            {pending.map((proposal) => (
              <li
                key={proposal.attention_id}
                id={`issue-proposal-${proposal.attention_id}`}
              >
                <a
                  href={chatLink(
                    data.chat_id,
                    proposal.question_message_id ?? data.source_message_id,
                  )}
                >
                  {proposal.status.question}
                </a>
              </li>
            ))}
          </ul>
        </div>
      ) : (
        !data.source_chat_archived &&
        !data.direct_origin &&
        current && (
          <ProposalApproval
            key={`${current.attention_id}-${current.status.version}`}
            chat={data.chat_id}
            attention={current.attention_id}
            status={current.status}
            inIssue
            onRefresh={onRefresh}
          />
        )
      )}
      {ordered.map((proposal) => (
        <ProposalReport
          key={proposal.attention_id}
          proposal={proposal}
          chat={data.chat_id}
          selected={proposal === current}
          inlineApproval={
            data.source_chat_archived === true || data.direct_origin === true
          }
          directOrigin={data.direct_origin}
          onRefresh={onRefresh}
        />
      ))}
      {proposals.length ? (
        reports.length > 0 && (
          <details className="proposal-other-reports">
            <summary>其他报告 ({reports.length})</summary>
            <DeliveredReports reports={reports} chat={reportChat} />
          </details>
        )
      ) : (
        <section className="detail-section" aria-labelledby="issue-reports">
          <div className="detail-section-heading">
            <h2 id="issue-reports">报告与评审材料</h2>
            {reports.length > 0 && <span>{reports.length} 份已回传报告</span>}
          </div>
          <DeliveredReports reports={reports} chat={reportChat} />
        </section>
      )}
      <IssueAttention
        key={`attention:${data.id}`}
        issue={data.id}
        chat={reportChat}
        decisions={decisions}
        historyBefore={data.decision_history_before}
        onRefresh={onRefresh}
      />
      <IssueTokenUsage key={`token-usage:${data.id}`} issue={data.id} />
    </>
  );
}

function WorkDeliveries({ data }: { data: IssueOverviewData }) {
  const reported = new Set([
    ...(data.reports ?? []).flatMap((report) => [
      ...report.artifacts.map(({ id }) => id),
      ...(report.history ?? []).flatMap((version) =>
        version.artifacts.map(({ id }) => id),
      ),
    ]),
    ...(data.proposals ?? []).flatMap((proposal) =>
      proposal.versions.flatMap((version) => [
        version.artifact.id,
        ...version.other_artifacts.map(({ id }) => id),
      ]),
    ),
  ]);
  const files = data.artifacts.filter((file) => !reported.has(file.id));
  if (!files.length) return null;
  return (
    <details className="work-deliveries">
      <summary>
        其他工作交付 <span>{files.length}</span>
      </summary>
      <p className="detail-muted">
        未作为上方报告附件展示，可能包含过程稿或其他交付。
      </p>
      <ul className="delivery-files" aria-label="其他工作交付">
        {files.map((file) => (
          <Delivery key={file.id} file={file} referenceArtifacts={[file]} />
        ))}
      </ul>
    </details>
  );
}

const closeBlockedLabels = {
  cancelled: "Issue 已取消",
  running: "仍有工作正在运行",
  queued: "仍有待执行或正在停止的工作",
  not_reviewing: "当前没有已交付、等待你评阅的报告",
} as const;

function overviewStage(data: IssueOverviewData) {
  return data.user_close?.status === "closed"
    ? "已结案"
    : issueStageLabels[data.stage];
}

function IssueCloseAction({
  availability,
  onClose,
  compact = false,
}: {
  availability?: IssueCloseAvailability;
  onClose: (attention: string) => void;
  compact?: boolean;
}) {
  if (!availability) return null;
  if (availability.status === "closed")
    return (
      <span className="issue-close-status" role="status">
        已结案
      </span>
    );
  if (availability.status !== "available")
    return (
      <span className="detail-muted">
        {closeBlockedLabels[availability.status]}
      </span>
    );
  const { attention_id } = availability;
  return (
    <>
      <button
        className="issue-action-button issue-close-button"
        type="button"
        aria-haspopup="dialog"
        onClick={() => onClose(attention_id)}
      >
        {!compact && (
          <svg
            aria-hidden="true"
            viewBox="0 0 16 16"
            width="14"
            height="14"
            fill="none"
            stroke="currentColor"
          >
            <circle cx="8" cy="8" r="5.8" />
            <path d="m5.4 8.1 1.7 1.7 3.5-3.5" />
          </svg>
        )}
        结案
      </button>
      {!compact && <span className="detail-muted">本次操作不会启动 Agent</span>}
    </>
  );
}

function IssueProperties({ data }: { data: IssueOverviewData }) {
  const structured = Boolean(data.proposals?.length);
  const children = (
    <ul>
      {data.children.map((child) => (
        <li key={child.id}>
          <a href={issueLink(child.id, child.short_number)}>
            {issueTitle(child.title, child.short_number)}
          </a>
        </li>
      ))}
    </ul>
  );
  return (
    <>
      <dl>
        <div>
          <dt>阶段</dt>
          <dd>{overviewStage(data)}</dd>
        </div>
        <div>
          <dt>负责人</dt>
          <dd>
            <AgentName
              name={data.owner_agent_id ?? "未领取"}
              link={data.owner_agent_link}
              preview={data.owner_agent_preview}
            />
          </dd>
        </div>
        {data.repo_ids.length > 0 && (
          <div>
            <dt>仓库</dt>
            <dd>{data.repo_ids.join(" · ")}</dd>
          </div>
        )}
        <div>
          <dt>来源</dt>
          <dd>
            {data.direct_origin ? (
              "直接创建"
            ) : (
              <a href={chatLink(data.chat_id)}>原对话</a>
            )}
          </dd>
        </div>
      </dl>
      {data.pulls.length > 0 && (
        <section>
          <h3>{pullSectionTitle(data.pulls)}</h3>
          <ul>
            {data.pulls.map((pull) => {
              const groups =
                data.feishu_group?.review_groups.flatMap(
                  ({ mr_url, group_url }) =>
                    mr_url === pull.url && group_url ? [group_url] : [],
                ) ?? [];
              return (
                <li key={pull.url}>
                  <PullAssociation pull={pull} />
                  {groups.map((url, index) => (
                    <a
                      className="review-group-link"
                      key={url}
                      href={url}
                      target="_blank"
                      rel="noreferrer"
                    >
                      打开评审群{groups.length > 1 && ` ${index + 1}`}
                    </a>
                  ))}
                </li>
              );
            })}
          </ul>
        </section>
      )}
      {data.children.length > 0 && (
        <section>
          {structured ? (
            <details className="proposal-children">
              <summary>子 Issue · {data.children.length}</summary>
              {children}
            </details>
          ) : (
            <>
              <h3>子 Issue</h3>
              {children}
            </>
          )}
        </section>
      )}
    </>
  );
}

export function IssueDetail({
  issue,
  chatId,
  onReachable,
  onOverview,
}: {
  issue: string;
  chatId: string;
  onReachable: (online: boolean) => void;
  onOverview: (overview: IssueOverviewData) => void;
}) {
  const [data, setData] = useState<IssueOverviewData | null>(null);
  const [refresh, setRefresh] = useState(0);
  const overviewRevision = useRef(0);
  const [error, setError] = useState("");
  const [wide, setWide] = useState(
    () => window.matchMedia("(min-width: 861px)").matches,
  );
  const propertiesDialog = useRef<HTMLDialogElement>(null);
  const closeDialog = useRef<HTMLDialogElement>(null);
  const review = useRef<string>(null);
  const [closing, setClosing] = useState(false);
  const [closeError, setCloseError] = useState("");

  useEffect(() => {
    const viewport = window.matchMedia("(min-width: 861px)");
    const update = () => setWide(viewport.matches);
    viewport.addEventListener("change", update);
    return () => viewport.removeEventListener("change", update);
  }, []);

  function confirmClose(attention: string) {
    review.current = attention;
    setCloseError("");
    closeDialog.current?.showModal();
  }

  async function submitClose() {
    if (!data || !review.current || closing) return;
    setClosing(true);
    try {
      await closeIssue(data.id, review.current);
      setCloseError("");
    } catch (error) {
      setCloseError(
        error instanceof Error ? error.message : "暂时无法结案，请重试。",
      );
    } finally {
      closeDialog.current?.close();
      setClosing(false);
      overviewRevision.current++;
      setRefresh((value) => value + 1);
    }
  }

  useEffect(() => {
    const controller = new AbortController();
    let timer: number;
    async function update() {
      const revision = overviewRevision.current;
      try {
        const result = await readIssueOverview(issue, controller.signal);
        if (
          !controller.signal.aborted &&
          revision === overviewRevision.current
        ) {
          setData(result);
          setError("");
          onOverview(result);
        }
      } catch (error) {
        if (!controller.signal.aborted) {
          setError(
            error instanceof Error ? error.message : "暂时无法读取 Issue 详情",
          );
        }
      }
      if (!controller.signal.aborted)
        timer = window.setTimeout(() => void update(), 5000);
    }
    void update();
    return () => {
      controller.abort();
      window.clearTimeout(timer);
    };
  }, [issue, refresh, onOverview]);

  const roster = useMemo(
    () => indexAgentPreviewRoster(data?.agent_roster),
    [data?.agent_roster],
  );

  return (
    <AgentPreviewRosterContext value={roster}>
      <Chat
        issue={issue}
        chatId={chatId}
        onReachable={onReachable}
        detail={{
          overviewLoaded: data !== null,
          refresh,
          structured: Boolean(data?.proposals?.length),
          header: (
            <>
              {error && (
                <p className="error" role="alert">
                  {error}
                </p>
              )}
              {data ? (
                <IssueSummary
                  data={data}
                  wide={wide}
                  onGroupAccepted={(receipt) => {
                    overviewRevision.current++;
                    setData((current) =>
                      current?.feishu_group &&
                      !current.feishu_group.group_url &&
                      current.feishu_group.state === data.feishu_group?.state
                        ? {
                            ...current,
                            feishu_group: {
                              ...current.feishu_group,
                              ...receipt,
                            },
                          }
                        : current,
                    );
                    setRefresh((value) => value + 1);
                  }}
                  onRefresh={() => setRefresh((value) => value + 1)}
                />
              ) : (
                !error && <p role="status">正在读取 Issue 详情…</p>
              )}
            </>
          ),
          work: data && <WorkDeliveries data={data} />,
          properties: data && wide && (
            <div className="detail-properties">
              <h2>工作属性</h2>
              <div className="issue-property-values">
                <IssueProperties data={data} />
              </div>
              {data.user_close && (
                <div className="issue-property-actions">
                  <IssueCloseAction
                    availability={data.user_close}
                    onClose={confirmClose}
                  />
                  {closeError && (
                    <span className="error" role="alert">
                      {closeError}
                    </span>
                  )}
                </div>
              )}
            </div>
          ),
          toolbar: data && !wide && (
            <div
              className="issue-mobile-bar"
              role="group"
              aria-label="Issue 操作"
            >
              <button
                type="button"
                className="issue-action-button"
                aria-haspopup="dialog"
                onClick={() => propertiesDialog.current?.showModal()}
              >
                工作属性
              </button>
              <IssueCloseAction
                availability={data.user_close}
                onClose={confirmClose}
                compact
              />
              {closeError && (
                <span className="error" role="alert">
                  {closeError}
                </span>
              )}
            </div>
          ),
        }}
      />
      {data && !wide && (
        <dialog
          ref={propertiesDialog}
          className="issue-detail-dialog"
          aria-labelledby="issue-mobile-properties-title"
        >
          <h2 id="issue-mobile-properties-title">工作属性</h2>
          <div className="detail-properties issue-properties-panel">
            <IssueProperties data={data} />
          </div>
          <form method="dialog" className="issue-dialog-actions">
            <button className="issue-action-button">返回</button>
          </form>
        </dialog>
      )}
      {data && (
        <dialog
          ref={closeDialog}
          className="issue-detail-dialog"
          aria-labelledby="issue-close-title"
          aria-describedby="issue-close-description"
          aria-busy={closing}
          onCancel={(event) => {
            if (closing) event.preventDefault();
          }}
        >
          <h2 id="issue-close-title">
            {data.short_number ? `结案 #${data.short_number}？` : "结案？"}
          </h2>
          <p id="issue-close-description">
            结束当前评阅，保留报告与历史。本次操作不会启动 Agent。
          </p>
          <div className="issue-dialog-actions">
            <button
              type="button"
              className="issue-action-button"
              disabled={closing}
              onClick={() => closeDialog.current?.close()}
            >
              返回
            </button>
            <button
              type="button"
              className="issue-action-button issue-confirm-button"
              disabled={closing}
              onClick={() => void submitClose()}
            >
              {closing ? "正在结案…" : "确认结案"}
            </button>
          </div>
        </dialog>
      )}
    </AgentPreviewRosterContext>
  );
}
