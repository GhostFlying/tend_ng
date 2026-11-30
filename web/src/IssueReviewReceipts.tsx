import type { IssueMessage } from "./api";
import { issueLink } from "./api";
import { markdownLink } from "./Markdown";
import "./issue-review-receipts.css";

function externalLink(value: string | undefined) {
  const href = value && markdownLink(value);
  return href?.startsWith("http") ? href : undefined;
}

function Timestamp({ value }: { value: string }) {
  const date = new Date(value);
  if (Number.isNaN(date.getTime())) return <span>{value}</span>;
  return (
    <time dateTime={date.toISOString()} title={value}>
      {date.toLocaleString(undefined, {
        dateStyle: "short",
        timeStyle: "medium",
      })}
    </time>
  );
}

export function IssueReviewReceipts({ run }: { run: IssueMessage }) {
  if (!run.review_comment_receipts?.length) return null;
  const issue = run.short_number ? `#${run.short_number}` : run.issue_title;
  return (
    <div className="issue-review-receipts">
      {run.review_comment_receipts.map(({ mr_number, mr_url, comments }) => {
        const mr = externalLink(mr_url);
        return (
          <details className="issue-review-receipt" key={comments[0].input_id}>
            <summary>
              收到 !{mr_number} 的 {comments.length} 条评审评论 · {run.author}（
              {issue}）
            </summary>
            <div className="issue-review-receipt-detail">
              <div className="issue-review-receipt-meta">
                {mr && (
                  <a href={mr} rel="noreferrer">
                    MR !{mr_number}
                  </a>
                )}
                <a href={issueLink(run.issue_id, run.short_number)}>
                  接收 Issue {issue}
                </a>
                {run.created_at != null && (
                  <span>
                    确认收件{" "}
                    <Timestamp
                      value={new Date(run.created_at * 1000).toISOString()}
                    />
                  </span>
                )}
              </div>
              <ol className="issue-review-comments">
                {comments.map((comment) => {
                  const author = comment.display_name || comment.username;
                  const href = externalLink(comment.comment_url);
                  return (
                    <li key={comment.input_id}>
                      <div className="issue-review-receipt-meta">
                        {author && <span>{author}</span>}
                        {comment.created_at && (
                          <Timestamp value={comment.created_at} />
                        )}
                        {href && (
                          <a href={href} rel="noreferrer">
                            原评论
                          </a>
                        )}
                      </div>
                      <div className="issue-review-comment-body">
                        {comment.body}
                      </div>
                    </li>
                  );
                })}
              </ol>
            </div>
          </details>
        );
      })}
    </div>
  );
}
