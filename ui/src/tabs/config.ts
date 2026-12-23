import {
  DEFAULT_CONFIG,
  type ConfigData,
  type ConfigResponse,
  type EnvOverrideInfo,
  type UpdateChannel,
  type UpdateCheckResult,
} from '../types';
import { escapeHtml, formatLocalTime, ICONS } from '../utils';

export interface ConfigTabCallbacks {
  onSave: (config: ConfigData) => Promise<void>;
  onCheckUpdate: (channel: UpdateChannel) => Promise<void>;
  onApplyUpdate: (target: 'agy_memory' | 'engram', channel: UpdateChannel) => Promise<void>;
  onRestartServer: () => Promise<void>;
  onResetDefaults?: () => void;
}

export interface ConfigViewModel {
  data: ConfigResponse | null;
  loading: boolean;
  saving: boolean;
  error: string | null;
  updateCheck: UpdateCheckResult | null;
  checkingUpdate: boolean;
  updatingTarget: 'agy_memory' | 'engram' | null;
  restarting: boolean;
}

const CUSTOM_SENTINEL = '__custom__';

function cloneConfig(c: ConfigData): ConfigData {
  return {
    auto_consolidate: { ...c.auto_consolidate },
    manual_consolidate: { ...c.manual_consolidate },
    update: { ...(c.update ?? DEFAULT_CONFIG.update) },
  };
}

function configsEqual(a: ConfigData, b: ConfigData): boolean {
  const au = a.update ?? DEFAULT_CONFIG.update;
  const bu = b.update ?? DEFAULT_CONFIG.update;
  return (
    a.auto_consolidate.enabled === b.auto_consolidate.enabled &&
    a.auto_consolidate.model === b.auto_consolidate.model &&
    a.auto_consolidate.min_sessions === b.auto_consolidate.min_sessions &&
    a.auto_consolidate.max_hours === b.auto_consolidate.max_hours &&
    a.manual_consolidate.model === b.manual_consolidate.model &&
    au.auto_enabled === bu.auto_enabled &&
    au.channel === bu.channel &&
    au.check_interval_hours === bu.check_interval_hours
  );
}

function findOverride(
  overrides: Record<string, EnvOverrideInfo>,
  dotKey: string,
  envVarName: string,
): EnvOverrideInfo | null {
  if (overrides[dotKey]) return overrides[dotKey];
  for (const val of Object.values(overrides)) {
    if (val && val.env_var === envVarName) return val;
  }
  return null;
}

export class ConfigTabView {
  private container: HTMLElement | null = null;
  private callbacks: ConfigTabCallbacks;
  private draft: ConfigData = cloneConfig(DEFAULT_CONFIG);
  private draftAutoCustom = false;
  private draftManualCustom = false;
  private initializedFromServer = false;
  private lastVm: ConfigViewModel | null = null;
  private validationError: string | null = null;

  constructor(callbacks: ConfigTabCallbacks) {
    this.callbacks = callbacks;
  }

  resetFromServer(res: ConfigResponse): void {
    this.draft = cloneConfig(res.config);
    const presets = res.model_presets ?? [];
    this.draftAutoCustom = !presets.includes(this.draft.auto_consolidate.model);
    this.draftManualCustom = !presets.includes(this.draft.manual_consolidate.model);
    this.initializedFromServer = true;
    this.validationError = null;
  }

  mount(container: HTMLElement, vm: ConfigViewModel): void {
    this.container = container;
    this.update(vm);
  }

  update(vm: ConfigViewModel): void {
    this.lastVm = vm;
    if (vm.data && !this.initializedFromServer) {
      this.resetFromServer(vm.data);
    }
    this.render();
  }

  private render(): void {
    if (!this.container || !this.lastVm) return;
    const vm = this.lastVm;

    if (vm.error) {
      this.container.innerHTML = `
        <div class="banner banner-danger">${ICONS.warning}<span>${escapeHtml(vm.error)}</span></div>
      `;
      return;
    }

    if (vm.loading && !vm.data) {
      this.container.innerHTML = `
        <div class="panel"><div class="empty-state"><div class="empty-title">正在读取配置…</div></div></div>
      `;
      return;
    }

    const data = vm.data;
    if (!data) return;

    const presets = data.model_presets ?? [];
    const overrides = data.env_overrides ?? {};
    const overrideCount = Object.keys(overrides).length;
    const dirty = !configsEqual(this.draft, data.config);

    const ovEnabled = findOverride(overrides, 'auto_consolidate.enabled', 'AGY_MEMORY_AUTO_CONSOLIDATE');
    const ovAutoModel = findOverride(overrides, 'auto_consolidate.model', 'AGY_MEMORY_AUTO_MODEL');
    const ovMinSessions = findOverride(
      overrides,
      'auto_consolidate.min_sessions',
      'AGY_MEMORY_AUTO_CONSOLIDATE_MIN_SESSIONS',
    );
    const ovMaxHours = findOverride(
      overrides,
      'auto_consolidate.max_hours',
      'AGY_MEMORY_AUTO_CONSOLIDATE_MAX_HOURS',
    );
    const ovManualModel = findOverride(overrides, 'manual_consolidate.model', 'AGY_MEMORY_MANUAL_MODEL');
    const ovUpdateEnabled = findOverride(overrides, 'update.auto_enabled', 'AGY_MEMORY_AUTO_UPDATE');
    const ovUpdateChannel = findOverride(overrides, 'update.channel', 'AGY_MEMORY_UPDATE_CHANNEL');

    const renderOverrideBadge = (ov: EnvOverrideInfo | null) =>
      ov
        ? `<div class="env-override-badge">${ICONS.warning}<span>环境变量覆盖中：<span class="mono">${escapeHtml(
            ov.env_var,
          )}=${escapeHtml(ov.value)}</span></span></div>`
        : '';

    const buildModelOptions = (selectedValue: string, isCustom: boolean) => {
      const opts = presets
        .map(
          (m) =>
            `<option value="${escapeHtml(m)}" ${!isCustom && selectedValue === m ? 'selected' : ''}>${escapeHtml(
              m,
            )}</option>`,
        )
        .join('');
      return `${opts}<option value="${CUSTOM_SENTINEL}" ${isCustom ? 'selected' : ''}>自定义…</option>`;
    };

    this.container.innerHTML = `
      <div class="config-wrap">
        <div class="banner banner-info" style="margin-bottom:0;">
          <span>配置将原子写入 <span class="mono">${escapeHtml(
            data.config_path,
          )}</span>，并于下次 SessionStart 与 /consolidate-memory 立即生效，无需重启 Antigravity。</span>
        </div>

        ${
          overrideCount > 0
            ? `<div class="banner banner-warning" style="margin-bottom:0;">
                ${ICONS.warning}
                <span>检测到 <strong>${overrideCount}</strong> 项环境变量正在覆盖配置文件（优先级：环境变量 &gt; config.json &gt; 默认值）。修改下方表单仍可保存至配置文件，但运行时将以环境变量为准。</span>
              </div>`
            : ''
        }

        ${
          this.validationError
            ? `<div class="banner banner-danger" style="margin-bottom:0;">${ICONS.warning}<span>${escapeHtml(
                this.validationError,
              )}</span></div>`
            : ''
        }

        <div class="config-card">
          <h3 class="config-section-title">后台自动整理 (SessionStart)</h3>

          <div class="form-row">
            <label class="form-label">
              <span>自动整理总开关</span>
              <span class="form-hint">开启后在满足积压或时间阈值时触发后台整理</span>
            </label>
            <div class="form-control">
              <label class="switch">
                <input type="checkbox" data-cfg-enabled ${this.draft.auto_consolidate.enabled ? 'checked' : ''} />
                <span class="switch-track"></span>
                <span>${this.draft.auto_consolidate.enabled ? '已开启' : '已暂停'}</span>
              </label>
              ${renderOverrideBadge(ovEnabled)}
            </div>
          </div>

          <div class="form-row">
            <label class="form-label" for="cfg-auto-model">
              <span>后台自动整理模型</span>
              <span class="form-hint">写入 &lt;auto-consolidate-due&gt; 供子 Agent 使用</span>
            </label>
            <div class="form-control">
              <div class="form-inline">
                <select id="cfg-auto-model" class="select-input" data-cfg-auto-select style="min-width: 240px;">
                  ${buildModelOptions(this.draft.auto_consolidate.model, this.draftAutoCustom)}
                </select>
                ${
                  this.draftAutoCustom
                    ? `<input
                        type="text"
                        class="text-input"
                        data-cfg-auto-custom
                        value="${escapeHtml(this.draft.auto_consolidate.model)}"
                        placeholder="输入自定义模型名称"
                        style="min-width: 220px;"
                      />`
                    : ''
                }
              </div>
              ${renderOverrideBadge(ovAutoModel)}
            </div>
          </div>

          <div class="form-row">
            <label class="form-label" for="cfg-min-sessions">
              <span>触发积压会话条数</span>
              <span class="form-hint">未整理会话达到该数量时触发（&ge; 1）</span>
            </label>
            <div class="form-control">
              <div class="form-inline">
                <input
                  id="cfg-min-sessions"
                  type="number"
                  min="1"
                  step="1"
                  class="text-input"
                  data-cfg-min-sessions
                  value="${this.draft.auto_consolidate.min_sessions}"
                  style="width: 110px;"
                />
                <span class="muted">条会话</span>
              </div>
              ${renderOverrideBadge(ovMinSessions)}
            </div>
          </div>

          <div class="form-row">
            <label class="form-label" for="cfg-max-hours">
              <span>最大整理间隔小时</span>
              <span class="form-hint">超过该时长且存在积压即触发；0 表示不按时间触发</span>
            </label>
            <div class="form-control">
              <div class="form-inline">
                <input
                  id="cfg-max-hours"
                  type="number"
                  min="0"
                  step="1"
                  class="text-input"
                  data-cfg-max-hours
                  value="${this.draft.auto_consolidate.max_hours}"
                  style="width: 110px;"
                />
                <span class="muted">小时</span>
              </div>
              ${renderOverrideBadge(ovMaxHours)}
            </div>
          </div>
        </div>

        <div class="config-card">
          <h3 class="config-section-title">手动整理 (/consolidate-memory)</h3>

          <div class="form-row">
            <label class="form-label" for="cfg-manual-model">
              <span>手动整理模型</span>
              <span class="form-hint">执行 /consolidate-memory 时通过 prepare 透传给技能</span>
            </label>
            <div class="form-control">
              <div class="form-inline">
                <select id="cfg-manual-model" class="select-input" data-cfg-manual-select style="min-width: 240px;">
                  ${buildModelOptions(this.draft.manual_consolidate.model, this.draftManualCustom)}
                </select>
                ${
                  this.draftManualCustom
                    ? `<input
                        type="text"
                        class="text-input"
                        data-cfg-manual-custom
                        value="${escapeHtml(this.draft.manual_consolidate.model)}"
                        placeholder="输入自定义模型名称"
                        style="min-width: 220px;"
                      />`
                    : ''
                }
              </div>
              ${renderOverrideBadge(ovManualModel)}
            </div>
          </div>
        </div>

        <div class="config-card">
          <h3 class="config-section-title">自动更新与版本（关于与更新）</h3>

          <div class="form-row">
            <label class="form-label">
              <span>后台自动检查并更新</span>
              <span class="form-hint">SessionStart 按冷却周期静默拉取 GitHub Releases 并自动校验/回滚</span>
            </label>
            <div class="form-control">
              <label class="switch">
                <input type="checkbox" data-cfg-update-enabled ${this.draft.update.auto_enabled ? 'checked' : ''} />
                <span class="switch-track"></span>
                <span>${this.draft.update.auto_enabled ? '已开启' : '仅手动检查'}</span>
              </label>
              ${renderOverrideBadge(ovUpdateEnabled)}
            </div>
          </div>

          <div class="form-row">
            <label class="form-label" for="cfg-update-channel">
              <span>发布渠道</span>
              <span class="form-hint">Stable 仅稳定版；Beta 含预发布版本</span>
            </label>
            <div class="form-control">
              <select id="cfg-update-channel" class="select-input" data-cfg-update-channel style="min-width: 180px;">
                <option value="stable" ${this.draft.update.channel === 'stable' ? 'selected' : ''}>Stable (稳定版)</option>
                <option value="beta" ${this.draft.update.channel === 'beta' ? 'selected' : ''}>Beta (含预发布)</option>
              </select>
              ${renderOverrideBadge(ovUpdateChannel)}
            </div>
          </div>

          <div class="form-row">
            <label class="form-label" for="cfg-update-interval">
              <span>后台检查间隔小时</span>
              <span class="form-hint">控制自动检查冷却时间（&ge; 1 小时）</span>
            </label>
            <div class="form-control">
              <div class="form-inline">
                <input
                  id="cfg-update-interval"
                  type="number"
                  min="1"
                  step="1"
                  class="text-input"
                  data-cfg-update-interval
                  value="${this.draft.update.check_interval_hours}"
                  style="width: 110px;"
                />
                <span class="muted">小时</span>
              </div>
            </div>
          </div>

          ${this.renderUpdateStatus(vm)}
        </div>

        <div class="config-footer">
          <span class="muted" style="font-size: 12px;">
            ${dirty ? '存在未保存的更改' : '当前表单与已保存配置一致'}
          </span>
          <div class="row-actions">
            <button type="button" class="btn" data-cfg-reset ${vm.saving ? 'disabled' : ''}>恢复默认</button>
            <button type="button" class="btn btn-primary" data-cfg-save ${vm.saving ? 'disabled' : ''}>
              ${vm.saving ? '正在保存…' : '保存配置'}
            </button>
          </div>
        </div>
      </div>
    `;

    this.bindEvents(presets);
  }

  private renderUpdateStatus(vm: ConfigViewModel): string {
    const chk = vm.updateCheck;
    const rt = vm.data?.runtime;
    const stale = Boolean(rt?.binary_stale);
    const busy = vm.checkingUpdate || vm.updatingTarget !== null || vm.restarting;
    const agy = chk?.agy_memory;
    const eng = chk?.engram;
    const staleBanner = stale
      ? `<div class="banner banner-warning" style="margin-top:0; margin-bottom:10px;">
          ${ICONS.warning}
          <span>检测到磁盘上的 <span class="mono">agy-memory</span> 二进制已更新（当前进程：${escapeHtml(
            rt?.stale_reason === 'deleted' ? '旧二进制已替换' : 'inode 已变更',
          )}）。点击「重启后端服务」可原地热切换（保留 stdio 连接）；若界面或工具清单有变化，请同步重开面板或刷新插件。</span>
        </div>`
      : '';
    const runtimeLine = rt
      ? `<div class="muted" style="font-size:12px; margin-bottom:8px;" title="${escapeHtml(rt.binary_path || '')}">
          当前运行后端：<span class="mono">v${escapeHtml(rt.running_version)}</span>
          ${
            stale
              ? ' · <span class="badge badge-warning" style="padding:0 6px;font-size:10px;">待重启切换</span>'
              : ' · <span class="badge badge-success" style="padding:0 6px;font-size:10px;">已同步</span>'
          }
        </div>`
      : '';
    const summaryRows = chk
      ? `
        <div class="meta-grid" style="margin-top: 12px;">
          <div class="meta-item">
            <span class="meta-key">agy-memory 版本</span>
            <span class="meta-val mono">
              v${escapeHtml(agy?.current_version || '?')}
              ${
                agy?.update_available
                  ? ` → <strong>${escapeHtml(agy.latest_tag || agy.latest_version || '')}</strong>`
                  : agy?.error
                    ? ` (检查失败)`
                    : ` (已是最新)`
              }
            </span>
          </div>
          <div class="meta-item">
            <span class="meta-key">engram 依赖版本</span>
            <span class="meta-val mono">
              ${eng?.current_version ? `v${escapeHtml(eng.current_version)}` : '未检测到'}
              ${
                eng?.update_available
                  ? ` → <strong>${escapeHtml(eng.latest_tag || eng.latest_version || '')}</strong>`
                  : eng?.error
                    ? ` (检查失败)`
                    : eng
                      ? ` (已是最新)`
                      : ''
              }
            </span>
          </div>
          <div class="meta-item" style="grid-column: 1 / -1;">
            <span class="meta-key">上次检查时间</span>
            <span class="meta-val">${escapeHtml(formatLocalTime(chk.checked_at, true))}</span>
          </div>
          ${
            agy?.error
              ? `<div class="meta-item" style="grid-column: 1 / -1;"><span class="meta-key">agy-memory 错误</span><span class="meta-val" style="color:var(--danger,#dc2626);">${escapeHtml(
                  agy.error,
                )}</span></div>`
              : ''
          }
          ${
            agy?.release_notes
              ? `<div class="meta-item" style="grid-column: 1 / -1;"><span class="meta-key">更新说明</span><span class="meta-val" style="white-space:pre-wrap;">${escapeHtml(
                  agy.release_notes,
                )}</span></div>`
              : ''
          }
        </div>
      `
      : `<div class="muted" style="font-size:12px; margin-top:10px;">点击「检查更新」查询 sunstrikes/agy-memory 与 engram 最新 GitHub Release。</div>`;

    return `
      <div style="border-top: 1px solid var(--border, rgba(128,128,128,0.2)); padding-top: 12px; margin-top: 6px;">
        ${staleBanner}
        ${runtimeLine}
        <div class="row-actions" style="flex-wrap: wrap; gap: 8px;">
          <button type="button" class="btn" data-upd-check ${busy ? 'disabled' : ''}>
            ${vm.checkingUpdate ? '正在检查…' : '检查更新'}
          </button>
          <button type="button" class="btn ${stale ? '' : 'btn-primary'}" data-upd-apply-agy ${busy ? 'disabled' : ''}>
            ${vm.updatingTarget === 'agy_memory' ? '正在更新…' : '一键更新 agy-memory'}
          </button>
          <button type="button" class="btn" data-upd-apply-engram ${busy ? 'disabled' : ''}>
            ${vm.updatingTarget === 'engram' ? '正在更新…' : '更新 engram 依赖'}
          </button>
          <button type="button" class="btn ${stale ? 'btn-primary' : ''}" data-upd-restart ${busy ? 'disabled' : ''} title="原地 exec() 热重启 mcp-ui 后端进程，保留 stdio 连接">
            ${vm.restarting ? '正在重启…' : '重启后端服务'}
          </button>
        </div>
        ${summaryRows}
      </div>
    `;
  }

  private bindEvents(presets: string[]): void {
    if (!this.container) return;

    this.container.querySelector<HTMLInputElement>('[data-cfg-enabled]')?.addEventListener('change', (e) => {
      this.draft.auto_consolidate.enabled = (e.target as HTMLInputElement).checked;
      this.validationError = null;
      this.render();
    });

    this.container.querySelector<HTMLSelectElement>('[data-cfg-auto-select]')?.addEventListener('change', (e) => {
      const val = (e.target as HTMLSelectElement).value;
      if (val === CUSTOM_SENTINEL) {
        this.draftAutoCustom = true;
      } else {
        this.draftAutoCustom = false;
        this.draft.auto_consolidate.model = val;
      }
      this.validationError = null;
      this.render();
      if (this.draftAutoCustom) {
        this.container?.querySelector<HTMLInputElement>('[data-cfg-auto-custom]')?.focus();
      }
    });

    this.container.querySelector<HTMLInputElement>('[data-cfg-auto-custom]')?.addEventListener('input', (e) => {
      this.draft.auto_consolidate.model = (e.target as HTMLInputElement).value;
      this.syncDirtyText();
    });

    this.container.querySelector<HTMLSelectElement>('[data-cfg-manual-select]')?.addEventListener('change', (e) => {
      const val = (e.target as HTMLSelectElement).value;
      if (val === CUSTOM_SENTINEL) {
        this.draftManualCustom = true;
      } else {
        this.draftManualCustom = false;
        this.draft.manual_consolidate.model = val;
      }
      this.validationError = null;
      this.render();
      if (this.draftManualCustom) {
        this.container?.querySelector<HTMLInputElement>('[data-cfg-manual-custom]')?.focus();
      }
    });

    this.container.querySelector<HTMLInputElement>('[data-cfg-manual-custom]')?.addEventListener('input', (e) => {
      this.draft.manual_consolidate.model = (e.target as HTMLInputElement).value;
      this.syncDirtyText();
    });

    this.container.querySelector<HTMLInputElement>('[data-cfg-min-sessions]')?.addEventListener('input', (e) => {
      const num = Number((e.target as HTMLInputElement).value);
      this.draft.auto_consolidate.min_sessions = Number.isFinite(num) ? Math.trunc(num) : 0;
      this.syncDirtyText();
    });

    this.container.querySelector<HTMLInputElement>('[data-cfg-max-hours]')?.addEventListener('input', (e) => {
      const num = Number((e.target as HTMLInputElement).value);
      this.draft.auto_consolidate.max_hours = Number.isFinite(num) ? Math.trunc(num) : -1;
      this.syncDirtyText();
    });

    this.container.querySelector<HTMLInputElement>('[data-cfg-update-enabled]')?.addEventListener('change', (e) => {
      this.draft.update.auto_enabled = (e.target as HTMLInputElement).checked;
      this.validationError = null;
      this.render();
    });

    this.container.querySelector<HTMLSelectElement>('[data-cfg-update-channel]')?.addEventListener('change', (e) => {
      const val = (e.target as HTMLSelectElement).value;
      this.draft.update.channel = val === 'beta' ? 'beta' : 'stable';
      this.syncDirtyText();
    });

    this.container.querySelector<HTMLInputElement>('[data-cfg-update-interval]')?.addEventListener('input', (e) => {
      const num = Number((e.target as HTMLInputElement).value);
      this.draft.update.check_interval_hours = Number.isFinite(num) ? Math.trunc(num) : 0;
      this.syncDirtyText();
    });

    this.container.querySelector('[data-upd-check]')?.addEventListener('click', () => {
      void this.callbacks.onCheckUpdate(this.draft.update.channel);
    });
    this.container.querySelector('[data-upd-apply-agy]')?.addEventListener('click', () => {
      void this.callbacks.onApplyUpdate('agy_memory', this.draft.update.channel);
    });
    this.container.querySelector('[data-upd-apply-engram]')?.addEventListener('click', () => {
      void this.callbacks.onApplyUpdate('engram', this.draft.update.channel);
    });
    this.container.querySelector('[data-upd-restart]')?.addEventListener('click', () => {
      void this.callbacks.onRestartServer();
    });

    this.container.querySelector('[data-cfg-reset]')?.addEventListener('click', () => {
      this.draft = cloneConfig(DEFAULT_CONFIG);
      this.draftAutoCustom = !presets.includes(this.draft.auto_consolidate.model);
      this.draftManualCustom = !presets.includes(this.draft.manual_consolidate.model);
      this.validationError = null;
      this.render();
      this.callbacks.onResetDefaults?.();
    });

    this.container.querySelector('[data-cfg-save]')?.addEventListener('click', () => {
      const autoModel = this.draft.auto_consolidate.model.trim();
      const manualModel = this.draft.manual_consolidate.model.trim();
      if (!autoModel) {
        this.validationError = '后台自动整理模型不能为空。';
        this.render();
        return;
      }
      if (!manualModel) {
        this.validationError = '手动整理模型不能为空。';
        this.render();
        return;
      }
      if (!Number.isInteger(this.draft.auto_consolidate.min_sessions) || this.draft.auto_consolidate.min_sessions < 1) {
        this.validationError = '触发积压会话条数必须为不小于 1 的整数。';
        this.render();
        return;
      }
      if (!Number.isInteger(this.draft.auto_consolidate.max_hours) || this.draft.auto_consolidate.max_hours < 0) {
        this.validationError = '最大整理间隔小时必须为不小于 0 的整数。';
        this.render();
        return;
      }
      if (!Number.isInteger(this.draft.update.check_interval_hours) || this.draft.update.check_interval_hours < 1) {
        this.validationError = '后台检查间隔小时必须为不小于 1 的整数。';
        this.render();
        return;
      }
      this.validationError = null;
      void this.callbacks.onSave({
        auto_consolidate: {
          enabled: this.draft.auto_consolidate.enabled,
          model: autoModel,
          min_sessions: this.draft.auto_consolidate.min_sessions,
          max_hours: this.draft.auto_consolidate.max_hours,
        },
        manual_consolidate: {
          model: manualModel,
        },
        update: {
          auto_enabled: this.draft.update.auto_enabled,
          channel: this.draft.update.channel,
          check_interval_hours: this.draft.update.check_interval_hours,
        },
      });
    });
  }

  private syncDirtyText(): void {
    const serverCfg = this.lastVm?.data?.config;
    const footerSpan = this.container?.querySelector<HTMLSpanElement>('.config-footer > span');
    if (serverCfg && footerSpan) {
      const dirty = !configsEqual(this.draft, serverCfg);
      footerSpan.textContent = dirty ? '存在未保存的更改' : '当前表单与已保存配置一致';
    }
  }
}
