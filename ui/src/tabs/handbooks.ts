import type { GitCommitItem, HandbooksResponse, RolloutSummaryItem } from '../types';
import {
  budgetTone,
  escapeHtml,
  formatBytes,
  formatLocalTime,
  formatNumber,
  formatRelativeTime,
  ICONS,
  pct,
  renderMarkdown,
} from '../utils';

export interface HandbooksTabCallbacks {
  onSelectScope: (scope: string) => void;
  onPreviewRollout: (relPath: string) => void;
  onDeleteRollout: (item: RolloutSummaryItem) => void;
  onRevertCommit: (commit: GitCommitItem) => void;
}

export interface HandbooksViewModel {
  data: HandbooksResponse | null;
  loading: boolean;
  error: string | null;
}

export class HandbooksTabView {
  private container: HTMLElement | null = null;
  private callbacks: HandbooksTabCallbacks;
  private summaryCollapsed = false;
  private summaryRaw = false;
  private memoryMdCollapsed = false;
  private memoryMdRaw = false;
  private gitCollapsed = false;
  private lastVm: HandbooksViewModel | null = null;

  constructor(callbacks: HandbooksTabCallbacks) {
    this.callbacks = callbacks;
  }

  mount(container: HTMLElement, vm: HandbooksViewModel): void {
    this.container = container;
    this.update(vm);
  }

  update(vm: HandbooksViewModel): void {
    this.lastVm = vm;
    if (!this.container) return;

    if (vm.error) {
      this.container.innerHTML = `
        <div class="banner banner-danger">${ICONS.warning}<span>${escapeHtml(vm.error)}</span></div>
      `;
      return;
    }

    if (vm.loading && !vm.data) {
      this.container.innerHTML = `
        <div class="panel"><div class="empty-state"><div class="empty-title">正在加载双层手册…</div></div></div>
      `;
      return;
    }

    const data = vm.data;
    if (!data) {
      this.container.innerHTML = `
        <div class="panel"><div class="empty-state"><div class="empty-title">暂无手册数据</div></div></div>
      `;
      return;
    }

    const sum = data.memory_summary;
    const sumRatio = pct(sum.est_tokens, sum.max_tokens);
    const sumTone = budgetTone(sum.est_tokens, sum.max_tokens, sum.over_budget);
    const mem = data.memory_md;

    this.container.innerHTML = `
      <div class="handbook-layout" style="${vm.loading ? 'opacity:0.72;' : ''}">
        <aside class="scope-sidebar" aria-label="手册作用域">
          <div class="scope-sidebar-title">作用域 (${data.scopes.length})</div>
          ${data.scopes
            .map(
              (s) => `
              <button
                type="button"
                class="scope-item ${s.scope === data.selected_scope ? 'active' : ''}"
                data-hb-scope="${escapeHtml(s.scope)}"
                title="${escapeHtml(s.label)} (${s.scope}) · summary: ${s.has_summary ? '有' : '无'} · MEMORY.md: ${
                  s.has_memory_md ? '有' : '无'
                } · 归档: ${s.rollout_count}"
              >
                <span class="scope-name">${escapeHtml(s.label)}</span>
                <span class="badge badge-neutral">${formatNumber(s.rollout_count)}</span>
              </button>
            `,
            )
            .join('')}
        </aside>

        <section class="handbook-main">
          <!-- memory_summary.md -->
          <div class="doc-card">
            <div class="doc-card-header">
              <div class="doc-card-title-group">
                <span class="doc-card-title">memory_summary.md</span>
                <span class="mono muted">${escapeHtml(sum.rel_path)}</span>
                ${
                  sum.exists
                    ? sum.valid_v1
                      ? `<span class="badge badge-success">${ICONS.check}v1 校验通过</span>`
                      : `<span class="badge badge-warning">${ICONS.warning}v1 格式异常</span>`
                    : `<span class="badge badge-neutral">尚未创建</span>`
                }
                ${sum.over_budget ? `<span class="badge badge-danger">超出预算</span>` : ''}
                <span class="badge badge-info" title="${escapeHtml(
                  sum.last_usage ? `最近注入: ${sum.last_usage}` : '尚未开场注入',
                )}">开场注入 ${formatNumber(sum.usage_count)} 次 · ${escapeHtml(
                  formatRelativeTime(sum.last_usage),
                )}</span>
              </div>
              <div class="doc-card-tools">
                ${
                  sum.exists && !this.summaryCollapsed
                    ? `
                      <div class="segmented">
                        <button type="button" class="segmented-btn ${!this.summaryRaw ? 'active' : ''}" data-sum-mode="render">渲染</button>
                        <button type="button" class="segmented-btn ${this.summaryRaw ? 'active' : ''}" data-sum-mode="raw">源码</button>
                      </div>
                    `
                    : ''
                }
                <button type="button" class="btn btn-sm btn-ghost" data-toggle-summary>
                  ${this.summaryCollapsed ? '展开' : '折叠'}
                </button>
              </div>
            </div>
            <div class="doc-card-body">
              <div class="budget-row" style="margin-bottom: ${this.summaryCollapsed ? '0' : '12px'};">
                <div class="budget-meta">
                  <span>Token 预算占用：<strong>${formatNumber(sum.est_tokens)}</strong> / ${formatNumber(
                    sum.max_tokens,
                  )} tokens (${sumRatio}%)</span>
                  <span class="mono">${formatNumber(sum.chars)} / ${formatNumber(sum.max_chars)} 字符</span>
                </div>
                <div class="progress-track">
                  <div class="progress-fill ${sumTone}" style="width: ${sumRatio}%"></div>
                </div>
              </div>
              ${
                this.summaryCollapsed
                  ? ''
                  : sum.exists
                    ? `<div class="doc-scroll">${
                        this.summaryRaw
                          ? `<pre class="doc-raw">${escapeHtml(sum.content)}</pre>`
                          : `<div class="md-body">${renderMarkdown(sum.content)}</div>`
                      }</div>`
                    : `<div class="muted">当前作用域尚未生成 memory_summary.md，将在记忆整理后自动创建。</div>`
              }
            </div>
          </div>

          <!-- MEMORY.md -->
          <div class="doc-card">
            <div class="doc-card-header">
              <div class="doc-card-title-group">
                <span class="doc-card-title">MEMORY.md</span>
                <span class="mono muted">${escapeHtml(mem.rel_path)}</span>
                <span class="badge badge-neutral">${formatNumber(mem.chars)} 字符 · ~${formatNumber(
                  mem.est_tokens,
                )} tok</span>
                <span class="badge badge-info" title="${escapeHtml(
                  mem.last_usage ? `最近读取: ${mem.last_usage}` : '尚未读取',
                )}">读取 ${formatNumber(mem.usage_count)} 次 · ${escapeHtml(formatRelativeTime(mem.last_usage))}</span>
              </div>
              <div class="doc-card-tools">
                ${
                  mem.exists && !this.memoryMdCollapsed
                    ? `
                      <div class="segmented">
                        <button type="button" class="segmented-btn ${!this.memoryMdRaw ? 'active' : ''}" data-mem-mode="render">渲染</button>
                        <button type="button" class="segmented-btn ${this.memoryMdRaw ? 'active' : ''}" data-mem-mode="raw">源码</button>
                      </div>
                    `
                    : ''
                }
                <button type="button" class="btn btn-sm btn-ghost" data-toggle-mem>
                  ${this.memoryMdCollapsed ? '展开' : '折叠'}
                </button>
              </div>
            </div>
            ${
              this.memoryMdCollapsed
                ? ''
                : `<div class="doc-card-body">
                    ${
                      mem.exists
                        ? `<div class="doc-scroll">${
                            this.memoryMdRaw
                              ? `<pre class="doc-raw">${escapeHtml(mem.content)}</pre>`
                              : `<div class="md-body">${renderMarkdown(mem.content)}</div>`
                          }</div>`
                        : `<div class="muted">当前作用域尚未生成 MEMORY.md。</div>`
                    }
                  </div>`
            }
          </div>

          <!-- rollout_summaries/ -->
          <div class="doc-card">
            <div class="doc-card-header">
              <div class="doc-card-title-group">
                <span class="doc-card-title">rollout_summaries/</span>
                <span class="badge badge-neutral">${formatNumber(data.rollouts.length)} 份归档</span>
              </div>
            </div>
            ${
              data.rollouts.length === 0
                ? `<div class="doc-card-body"><div class="muted">当前作用域暂无 rollout_summaries 归档文件。</div></div>`
                : `<div class="table-scroll">
                    <table class="data-table">
                      <thead>
                        <tr>
                          <th>文件名 / 配对 Engram</th>
                          <th>创建时间</th>
                          <th>大小</th>
                          <th>读取次数</th>
                          <th class="col-actions">操作</th>
                        </tr>
                      </thead>
                      <tbody>
                        ${data.rollouts
                          .map(
                            (r) => `
                            <tr class="clickable-row" data-rollout-row="${escapeHtml(r.rel_path)}">
                              <td>
                                <div class="cell-title-wrap">
                                  <span class="cell-title mono">${escapeHtml(r.filename)}</span>
                                  ${
                                    r.paired_engram_topic
                                      ? `<span class="cell-sub mono" title="${escapeHtml(
                                          r.paired_engram_topic,
                                        )}">配对: ${escapeHtml(r.paired_engram_topic)}</span>`
                                      : `<span class="cell-sub">无配对 Engram 主题</span>`
                                  }
                                </div>
                              </td>
                              <td class="cell-time" title="${escapeHtml(r.created_at)}">${escapeHtml(
                                formatLocalTime(r.created_at),
                              )}</td>
                              <td class="mono muted">${escapeHtml(formatBytes(r.size_bytes))}</td>
                              <td>
                                <div class="usage-cell" title="${escapeHtml(
                                  r.last_usage ? `最近读取: ${r.last_usage}` : '尚未读取',
                                )}">
                                  <span class="usage-count ${r.usage_count > 0 ? 'hot' : ''}">${formatNumber(
                                    r.usage_count,
                                  )}</span>
                                  <span class="muted" style="font-size:11.5px;">${escapeHtml(
                                    formatRelativeTime(r.last_usage),
                                  )}</span>
                                </div>
                              </td>
                              <td class="col-actions">
                                <div class="row-actions">
                                  <button type="button" class="btn btn-sm" data-rollout-preview="${escapeHtml(
                                    r.rel_path,
                                  )}">${ICONS.eye}预览</button>
                                  <button type="button" class="btn btn-sm btn-ghost" data-rollout-delete="${escapeHtml(
                                    r.rel_path,
                                  )}">${ICONS.trash}删除</button>
                                </div>
                              </td>
                            </tr>
                          `,
                          )
                          .join('')}
                      </tbody>
                    </table>
                  </div>`
            }
          </div>

          <!-- Git history -->
          <div class="doc-card">
            <div class="doc-card-header">
              <div class="doc-card-title-group">
                ${ICONS.git}
                <span class="doc-card-title">~/.agy-memory Git 版本历史</span>
                <span class="badge badge-neutral">最近 ${formatNumber(data.commits.length)} 条</span>
              </div>
              <div class="doc-card-tools">
                <button type="button" class="btn btn-sm btn-ghost" data-toggle-git>
                  ${this.gitCollapsed ? '展开' : '折叠'}
                </button>
              </div>
            </div>
            ${
              this.gitCollapsed
                ? ''
                : data.commits.length === 0
                  ? `<div class="doc-card-body"><div class="muted">暂无 Git 提交历史。</div></div>`
                  : `<div class="table-scroll">
                      <table class="data-table">
                        <thead>
                          <tr>
                            <th>Commit</th>
                            <th>时间</th>
                            <th>提交说明</th>
                            <th class="col-actions">操作</th>
                          </tr>
                        </thead>
                        <tbody>
                          ${data.commits
                            .map(
                              (c, idx) => `
                              <tr>
                                <td>
                                  <span class="badge badge-neutral mono" title="${escapeHtml(c.sha)}">${escapeHtml(
                                    c.short_sha,
                                  )}</span>
                                  ${idx === 0 ? `<span class="badge badge-success" style="margin-left:4px;">当前</span>` : ''}
                                </td>
                                <td class="cell-time" title="${escapeHtml(c.date)}">${escapeHtml(
                                  formatLocalTime(c.date),
                                )}</td>
                                <td>${escapeHtml(c.message)}</td>
                                <td class="col-actions">
                                  <button
                                    type="button"
                                    class="btn btn-sm"
                                    data-git-revert="${escapeHtml(c.sha)}"
                                    ${idx === 0 ? 'disabled title="已是当前最新版本"' : ''}
                                  >${ICONS.restore}安全回滚</button>
                                </td>
                              </tr>
                            `,
                            )
                            .join('')}
                        </tbody>
                      </table>
                    </div>`
            }
          </div>
        </section>
      </div>
    `;

    this.bindEvents(data);
  }

  private bindEvents(data: HandbooksResponse): void {
    if (!this.container) return;

    this.container.querySelectorAll<HTMLButtonElement>('[data-hb-scope]').forEach((btn) => {
      btn.addEventListener('click', () => {
        const scope = btn.dataset.hbScope;
        if (scope && scope !== data.selected_scope) {
          this.callbacks.onSelectScope(scope);
        }
      });
    });

    this.container.querySelector('[data-toggle-summary]')?.addEventListener('click', () => {
      this.summaryCollapsed = !this.summaryCollapsed;
      if (this.lastVm) this.update(this.lastVm);
    });
    this.container.querySelectorAll<HTMLButtonElement>('[data-sum-mode]').forEach((btn) => {
      btn.addEventListener('click', () => {
        this.summaryRaw = btn.dataset.sumMode === 'raw';
        if (this.lastVm) this.update(this.lastVm);
      });
    });

    this.container.querySelector('[data-toggle-mem]')?.addEventListener('click', () => {
      this.memoryMdCollapsed = !this.memoryMdCollapsed;
      if (this.lastVm) this.update(this.lastVm);
    });
    this.container.querySelectorAll<HTMLButtonElement>('[data-mem-mode]').forEach((btn) => {
      btn.addEventListener('click', () => {
        this.memoryMdRaw = btn.dataset.memMode === 'raw';
        if (this.lastVm) this.update(this.lastVm);
      });
    });

    this.container.querySelector('[data-toggle-git]')?.addEventListener('click', () => {
      this.gitCollapsed = !this.gitCollapsed;
      if (this.lastVm) this.update(this.lastVm);
    });

    const rolloutMap = new Map(data.rollouts.map((r) => [r.rel_path, r]));

    this.container.querySelectorAll<HTMLTableRowElement>('[data-rollout-row]').forEach((tr) => {
      tr.addEventListener('click', () => {
        const relPath = tr.dataset.rolloutRow;
        if (relPath) this.callbacks.onPreviewRollout(relPath);
      });
    });

    this.container.querySelectorAll<HTMLButtonElement>('[data-rollout-preview]').forEach((btn) => {
      btn.addEventListener('click', (e) => {
        e.stopPropagation();
        const relPath = btn.dataset.rolloutPreview;
        if (relPath) this.callbacks.onPreviewRollout(relPath);
      });
    });

    this.container.querySelectorAll<HTMLButtonElement>('[data-rollout-delete]').forEach((btn) => {
      btn.addEventListener('click', (e) => {
        e.stopPropagation();
        const item = rolloutMap.get(btn.dataset.rolloutDelete || '');
        if (item) this.callbacks.onDeleteRollout(item);
      });
    });

    const commitMap = new Map(data.commits.map((c) => [c.sha, c]));
    this.container.querySelectorAll<HTMLButtonElement>('[data-git-revert]').forEach((btn) => {
      btn.addEventListener('click', () => {
        const commit = commitMap.get(btn.dataset.gitRevert || '');
        if (commit) this.callbacks.onRevertCommit(commit);
      });
    });
  }
}
