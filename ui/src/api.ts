import {
  App,
  applyDocumentTheme,
  applyHostStyleVariables,
} from '@modelcontextprotocol/ext-apps';
import type {
  ConfigData,
  ConfigResponse,
  HandbooksResponse,
  ListMemoriesParams,
  ListMemoriesResponse,
  MemoryDetail,
  MutateHandbookParams,
  MutateHandbookResponse,
  MutateMemoryParams,
  MutateMemoryResponse,
  OpenDashboardPayload,
  OverviewData,
  RolloutDetail,
} from './types';

type CallToolResultLike = {
  content?: Array<{ type?: string; text?: string }>;
  structuredContent?: unknown;
  isError?: boolean;
};

function extractTextContent(result: CallToolResultLike): string {
  if (!Array.isArray(result.content)) return '';
  return result.content
    .filter((c) => c && c.type === 'text' && typeof c.text === 'string')
    .map((c) => c.text as string)
    .join('\n')
    .trim();
}

function unwrapToolResult<T>(result: CallToolResultLike, toolName: string): T {
  if (result.isError) {
    const errText = extractTextContent(result) || `工具 ${toolName} 执行失败`;
    throw new Error(errText);
  }
  if (result.structuredContent !== undefined && result.structuredContent !== null) {
    return result.structuredContent as T;
  }
  const text = extractTextContent(result);
  if (text) {
    try {
      return JSON.parse(text) as T;
    } catch {
      // fall through
    }
  }
  throw new Error(`工具 ${toolName} 未返回有效的 structuredContent`);
}

function isOverviewData(val: unknown): val is OverviewData {
  return (
    typeof val === 'object' &&
    val !== null &&
    'active_memories' in val &&
    'summaries' in val
  );
}

export interface BridgeHandlers {
  onToolInput?: () => void;
  onInitialOverview: (overview: OverviewData) => void;
  onFallbackLoad: () => void;
  onConnectError?: (err: Error) => void;
}

export class MemoryApiBridge {
  readonly app: App;
  private initialResultReceived = false;
  private connected = false;

  constructor() {
    this.app = new App({ name: 'agy-memory', version: '0.1.0' }, {});
  }

  private applyHostTheme(
    theme?: 'light' | 'dark',
    variables?: Parameters<typeof applyHostStyleVariables>[0],
  ): void {
    if (theme) {
      applyDocumentTheme(theme);
      document.documentElement.dataset.theme = theme;
    }
    if (variables) {
      applyHostStyleVariables(variables);
    }
  }

  async connect(handlers: BridgeHandlers): Promise<void> {
    // Register all handlers BEFORE calling app.connect() so no host notification is missed.
    this.app.ontoolinput = () => {
      handlers.onToolInput?.();
    };

    this.app.ontoolresult = (result) => {
      const res = result as CallToolResultLike;
      if (res.isError) {
        const msg = extractTextContent(res) || '初始化工具执行失败';
        handlers.onConnectError?.(new Error(msg));
        return;
      }
      const sc = res.structuredContent as OpenDashboardPayload | OverviewData | undefined;
      if (sc && typeof sc === 'object' && 'overview' in sc && isOverviewData(sc.overview)) {
        this.initialResultReceived = true;
        handlers.onInitialOverview(sc.overview);
        return;
      }
      if (isOverviewData(sc)) {
        this.initialResultReceived = true;
        handlers.onInitialOverview(sc);
        return;
      }
      const text = extractTextContent(res);
      if (text) {
        try {
          const parsed = JSON.parse(text) as OpenDashboardPayload | OverviewData;
          if (parsed && typeof parsed === 'object' && 'overview' in parsed && isOverviewData(parsed.overview)) {
            this.initialResultReceived = true;
            handlers.onInitialOverview(parsed.overview);
            return;
          }
          if (isOverviewData(parsed)) {
            this.initialResultReceived = true;
            handlers.onInitialOverview(parsed);
          }
        } catch {
          // ignore non-JSON summary text
        }
      }
    };

    this.app.onhostcontextchanged = (ctx) => {
      this.applyHostTheme(ctx.theme, ctx.styles?.variables);
    };

    try {
      await this.app.connect();
      this.connected = true;
      const ctx = this.app.getHostContext();
      this.applyHostTheme(ctx?.theme, ctx?.styles?.variables);

      // Fallback initial load if ontoolresult hasn't fired within 300ms after connect()
      window.setTimeout(() => {
        if (!this.initialResultReceived) {
          handlers.onFallbackLoad();
        }
      }, 300);
    } catch (err) {
      const error = err instanceof Error ? err : new Error(String(err));
      handlers.onConnectError?.(error);
    }
  }

  isConnected(): boolean {
    return this.connected;
  }

  private async call<T>(name: string, args: Record<string, unknown> = {}): Promise<T> {
    const result = await this.app.callServerTool({
      name,
      arguments: args,
    });
    return unwrapToolResult<T>(result as CallToolResultLike, name);
  }

  getOverview(): Promise<OverviewData> {
    return this.call<OverviewData>('ui_get_overview', {});
  }

  listMemories(params: ListMemoriesParams): Promise<ListMemoriesResponse> {
    const args: Record<string, unknown> = {};
    if (params.query !== undefined && params.query.trim() !== '') args.query = params.query.trim();
    if (params.project) args.project = params.project;
    if (params.mem_type) args.mem_type = params.mem_type;
    if (params.important_only !== undefined) args.important_only = params.important_only;
    if (params.deleted_only !== undefined) args.deleted_only = params.deleted_only;
    if (params.sort_by) args.sort_by = params.sort_by;
    if (params.limit !== undefined) args.limit = params.limit;
    if (params.offset !== undefined) args.offset = params.offset;
    return this.call<ListMemoriesResponse>('ui_list_memories', args);
  }

  getMemoryDetail(id: number): Promise<MemoryDetail> {
    return this.call<MemoryDetail>('ui_get_memory_detail', { id });
  }

  mutateMemory(params: MutateMemoryParams): Promise<MutateMemoryResponse> {
    const args: Record<string, unknown> = {
      action: params.action,
      ids: params.ids,
    };
    if (params.force_pinned !== undefined) {
      args.force_pinned = params.force_pinned;
    }
    return this.call<MutateMemoryResponse>('ui_mutate_memory', args);
  }

  getHandbooks(scope?: string): Promise<HandbooksResponse> {
    return this.call<HandbooksResponse>('ui_get_handbooks', scope ? { scope } : {});
  }

  getRolloutDetail(relPath: string): Promise<RolloutDetail> {
    return this.call<RolloutDetail>('ui_get_rollout_detail', { rel_path: relPath });
  }

  mutateHandbook(params: MutateHandbookParams): Promise<MutateHandbookResponse> {
    if (params.action === 'delete_rollout') {
      const args: Record<string, unknown> = {
        action: 'delete_rollout',
        rel_path: params.rel_path,
      };
      if (params.also_soft_delete_engram !== undefined) {
        args.also_soft_delete_engram = params.also_soft_delete_engram;
      }
      return this.call<MutateHandbookResponse>('ui_mutate_handbook', args);
    }
    return this.call<MutateHandbookResponse>('ui_mutate_handbook', {
      action: 'revert_to_commit',
      commit_sha: params.commit_sha,
    });
  }

  getConfig(): Promise<ConfigResponse> {
    return this.call<ConfigResponse>('ui_get_config', {});
  }

  saveConfig(config: ConfigData): Promise<ConfigResponse> {
    return this.call<ConfigResponse>('ui_save_config', { config });
  }
}
