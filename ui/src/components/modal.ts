import { escapeHtml, ICONS } from '../utils';

export interface ModalAction {
  id: string;
  label: string;
  variant?: 'default' | 'primary' | 'danger' | 'warning';
}

export interface ModalConfig {
  title: string;
  icon?: string;
  bodyHtml: string;
  actions: ModalAction[];
  onAction: (actionId: string, dialogEl: HTMLElement) => Promise<boolean | void> | boolean | void;
}

export class ModalManager {
  private host: HTMLElement | null = null;
  private activeConfig: ModalConfig | null = null;
  private busy = false;
  private keyHandler: (e: KeyboardEvent) => void;

  constructor() {
    this.keyHandler = (e: KeyboardEvent) => {
      if (e.key === 'Escape' && this.activeConfig && !this.busy) {
        this.close();
      }
    };
    window.addEventListener('keydown', this.keyHandler);
  }

  mount(host: HTMLElement): void {
    this.host = host;
  }

  open(config: ModalConfig): void {
    this.activeConfig = config;
    this.busy = false;
    this.render();
  }

  close(): void {
    this.activeConfig = null;
    this.busy = false;
    if (this.host) this.host.innerHTML = '';
  }

  private render(): void {
    if (!this.host) return;
    if (!this.activeConfig) {
      this.host.innerHTML = '';
      return;
    }
    const cfg = this.activeConfig;
    const btnClass = (variant?: ModalAction['variant']) => {
      if (variant === 'primary') return 'btn btn-primary';
      if (variant === 'danger') return 'btn btn-danger';
      if (variant === 'warning') return 'btn btn-warning';
      return 'btn';
    };

    this.host.innerHTML = `
      <div class="modal-backdrop" data-modal-backdrop>
        <div class="modal-dialog" role="dialog" aria-modal="true" aria-label="${escapeHtml(cfg.title)}">
          <div class="modal-header">
            <h3 class="modal-title">${cfg.icon ? cfg.icon : ''}${escapeHtml(cfg.title)}</h3>
            <button class="btn-icon" type="button" data-modal-close aria-label="关闭">${ICONS.close}</button>
          </div>
          <div class="modal-body">${cfg.bodyHtml}</div>
          <div class="modal-footer">
            ${cfg.actions
              .map(
                (a) =>
                  `<button class="${btnClass(a.variant)}" type="button" data-modal-action="${escapeHtml(
                    a.id,
                  )}">${escapeHtml(a.label)}</button>`,
              )
              .join('')}
          </div>
        </div>
      </div>
    `;

    const backdrop = this.host.querySelector<HTMLElement>('[data-modal-backdrop]');
    const dialog = this.host.querySelector<HTMLElement>('.modal-dialog');
    const closeBtn = this.host.querySelector<HTMLButtonElement>('[data-modal-close]');

    backdrop?.addEventListener('click', (e) => {
      if (e.target === backdrop && !this.busy) {
        this.close();
      }
    });
    closeBtn?.addEventListener('click', () => {
      if (!this.busy) this.close();
    });

    this.host.querySelectorAll<HTMLButtonElement>('[data-modal-action]').forEach((btn) => {
      btn.addEventListener('click', async () => {
        if (this.busy || !dialog) return;
        const actionId = btn.dataset.modalAction || '';
        if (actionId === 'cancel') {
          this.close();
          return;
        }
        this.busy = true;
        this.setButtonsDisabled(true);
        try {
          const keepOpen = await cfg.onAction(actionId, dialog);
          if (keepOpen !== true) {
            this.close();
          } else {
            this.busy = false;
            this.setButtonsDisabled(false);
          }
        } catch {
          this.busy = false;
          this.setButtonsDisabled(false);
        }
      });
    });
  }

  private setButtonsDisabled(disabled: boolean): void {
    this.host?.querySelectorAll<HTMLButtonElement>('button').forEach((b) => {
      b.disabled = disabled;
    });
  }
}
