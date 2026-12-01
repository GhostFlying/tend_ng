import { useState } from "react";
import type { CSSProperties } from "react";
import type {
  TokenBreakdown,
  TokenEstimate,
  TokenField,
  TokenModelRow,
} from "./api";
import { ModelDetails } from "./TokenModelUsage";
import { fieldNote, RequestCount, UsageMethod } from "./TokenUsageSummary";
import {
  compareTokens,
  displayUsd,
  format,
  percent,
  shortTokens,
  tokens,
} from "./tokenDisplay";

export function Cost({ estimate }: { estimate?: TokenEstimate }) {
  const usd = estimate?.usd;
  return (
    <bdi
      title={
        usd == null
          ? "无可计金额"
          : `$${usd}${estimate?.partial ? " · 部分估算" : ""}`
      }
    >
      {usd == null ? "—" : displayUsd(usd)}
    </bdi>
  );
}

export function Share({
  part,
  whole,
}: {
  part: TokenField;
  whole: TokenField;
}) {
  const label = percent(part.tokens, whole.tokens);
  return (
    <span className="ut-share">
      <span className="ut-track" aria-hidden="true">
        <i style={{ width: label === "—" ? "0" : label.replace("<", "") }} />
      </span>
      {label}
    </span>
  );
}

function Quantity({ field, row }: { field: TokenField; row: TokenModelRow }) {
  const note = fieldNote(field, row);
  return (
    <bdi title={[tokens(field), note].filter(Boolean).join(" · ")}>
      {shortTokens(field)}
      {field.tokens !== null && note && <sup aria-label="部分请求">*</sup>}
    </bdi>
  );
}

function Model({
  row,
  total,
  overview,
  tone,
}: {
  row: TokenModelRow;
  total: TokenField;
  overview: boolean;
  tone: string;
}) {
  const [open, setOpen] = useState(false);
  const sample = row.cache_hit_sample;
  const hit = percent(sample?.cached_input_tokens, sample?.input_tokens);
  const coverage = `命中率适用 ${sample?.requests ?? 0} / ${row.reported_requests} 条请求`;
  return (
    <details
      className="ut-model"
      style={{ "--tone": tone } as CSSProperties}
      onToggle={(event) => setOpen(event.currentTarget.open)}
    >
      <summary>
        <strong className="ut-model-name">
          {overview && <i />}
          {row.model ?? "未识别模型"}
        </strong>
        {overview && (
          <span className="ut-model-share">
            <b>
              <Quantity field={row.total_tokens} row={row} />
            </b>{" "}
            <small className="ut-mobile">Token · </small>
            <Share part={row.total_tokens} whole={total} />
          </span>
        )}
        <span className="ut-input">
          <small className="ut-mobile">输入</small>
          <Quantity field={row.input_tokens} row={row} />
        </span>
        <span className="ut-cache">
          <small className="ut-mobile">缓存读取 · 命中率</small>
          <Quantity field={row.cached_input_tokens} row={row} />{" "}
          <small className="ut-hit" title={coverage}>
            <span aria-hidden="true"> · </span>
            {hit}
            {sample && sample.requests < row.reported_requests && (
              <sup aria-label="部分请求">*</sup>
            )}
          </small>
        </span>
        <span className="ut-output">
          <small className="ut-mobile">输出</small>
          <Quantity field={row.output_tokens} row={row} />
        </span>
        <strong className="ut-cost">
          <Cost estimate={row.estimate} />
        </strong>
      </summary>
      {open && (
        <div className="ut-model-audit">
          <RequestCount usage={row} />
          <p>
            {coverage}
            {sample &&
              ` · ${format.format(BigInt(sample.cached_input_tokens))} / ${format.format(BigInt(sample.input_tokens))} Token`}
          </p>
          <ModelDetails row={row} />
        </div>
      )}
    </details>
  );
}

export function Models({
  usage,
  label,
  overview = false,
}: {
  usage: TokenBreakdown;
  label: string;
  overview?: boolean;
}) {
  const models = [...(usage.models ?? [])].sort((left, right) =>
    compareTokens(left.total_tokens, right.total_tokens),
  );
  return (
    <section
      className={
        overview ? "ut-models ut-overview-models" : "ut-models ut-model-panel"
      }
      aria-label={label}
    >
      {overview ? (
        <header className="ut-section-title">
          <h2>{label}</h2>
          <small>按用量排序</small>
        </header>
      ) : (
        <p className="ut-panel-title">{label}</p>
      )}
      <div className="ut-model-cols" aria-hidden="true">
        <span>模型</span>
        {overview && <span>Token · 占比</span>}
        <span>输入</span>
        <span>缓存读取 · 命中率</span>
        <span>输出</span>
        <span>预估费用</span>
      </div>
      {models.map((row, index) => (
        <Model
          key={row.model ?? ""}
          row={row}
          total={usage.total_tokens}
          overview={overview}
          tone={
            row.model == null
              ? "#92999e"
              : ["#426e64", "#677e98", "#896c77"][index % 3]
          }
        />
      ))}
      {!models.length && <p className="ut-note">没有可用于模型分组的请求。</p>}
    </section>
  );
}

export function Overview({
  usage,
  filtered,
}: {
  usage: TokenBreakdown;
  filtered: boolean;
}) {
  const unpriced = usage.estimate?.unpriced_requests;
  return (
    <section aria-label="全系统 Agent 用量" className="ut-overview">
      <div className="ut-stats">
        <div>
          <span>总 Token</span>
          <strong>{shortTokens(usage.total_tokens)}</strong>
          <small>
            {tokens(usage.total_tokens)} Token
            {fieldNote(usage.total_tokens, usage) &&
              ` · ${fieldNote(usage.total_tokens, usage)}`}
          </small>
        </div>
        <div>
          <span>预估费用</span>
          <strong>
            <Cost estimate={usage.estimate} />
          </strong>
          <small>
            {unpriced
              ? `${format.format(unpriced)} 条请求未计价`
              : usage.estimate?.partial
                ? "部分分项未计价"
                : `已记录 ${format.format(usage.reported_requests)} 条请求`}
          </small>
        </div>
      </div>
      <Models usage={usage} label="按模型" overview />
      <p className="ut-note">
        缓存读取计入输入，命中率按适用请求的 Token 计算。*
        表示部分请求，展开模型可对账。
      </p>
      <UsageMethod usage={usage} global filtered={filtered} />
    </section>
  );
}
