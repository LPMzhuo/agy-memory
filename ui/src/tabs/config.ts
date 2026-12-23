import {
  DEFAULT_CONFIG,
  type ConfigData,
  type ConfigResponse,
  type EnvOverrideInfo,
} from '../types';
import { escapeHtml, ICONS } from '../utils';

export interface ConfigTabCallbacks {
  onSave: (config: ConfigData) => Promise<void>;
  onResetDefaults?: () => void;
}

export interface ConfigViewModel {
  data: ConfigResponse | null;
  loading: boolean;
  saving: boolean;
  error: string | null;
}

const CUSTOM_SENTINEL = '__custom__';

function cloneConfig(c: ConfigData): ConfigData {
  return {
    auto_consolidate: { ...c.auto_consolidate },
    manual_consolidate: { ...c.manual_consolidate },
  };
}

function configsEqual(a: ConfigData, b: ConfigData): boolean {
  return (
    a.auto_consolidate.enabled === b.auto_consolidate.enabled &&
    a.auto_consolidate.model === b.auto_consolidate.model &&
    a.auto_consolidate.min_sessions === b.auto_consolidate.min_sessions &&
    a.auto_consolidate.max_hours === b.auto_consolidate.max_hours &&
    a.manual_consolidate.model === b.manual_consolidate.model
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
