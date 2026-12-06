import { makeAutoObservable, runInAction } from 'mobx';
import { nativeClient } from '../../upstream-api/client';
import { consumeConversationStream } from '../../conversation-stream';
import type { AiConversation, AiStoredMessage, AiStoredRun, AiUsageEvent } from '../../generated';
import { RootStore } from './root';
import { NativeAiCatalogStore } from './nativeAiCatalogStore';
import { eventBus } from '@/lib/event';
export class NativeAiStore {
  sid = 'NativeAiStore';
  conversations: AiConversation[] = [];
  conversation: AiConversation | null = null;
  messages: AiStoredMessage[] = [];
  input = '';
  mode: 'chat' | 'notes' = 'chat';
  modelId: string | null = null;
  busy = false;
  error = '';
  state = '';
  trimmed = false;
  usage: AiUsageEvent | null = null;
  run: AiStoredRun | null = null;
  nextCursor: string | null = null;
  messageCursor: string | null = null;
  loading = false;
  private sessionToken: string | null = null;
  private active: AbortController | null = null;
  private epoch = 0;
  private timer: ReturnType<typeof setTimeout> | null = null;
  constructor() {
    try { this.sessionToken = JSON.parse(localStorage.getItem('blinkoToken') ?? 'null')?.token ?? null; } catch { /* unauthenticated */ }
    makeAutoObservable(this, {
      sessionToken: false,
      active: false,
      epoch: false,
      timer: false
    } as any, {
      autoBind: true
    });
    eventBus.on('user:signout', this.reset);
    eventBus.on('user:token', this.handleToken);
  }
  handleToken(data: {token?: string} | null) {
    const next = data?.token ?? null;
    if (next !== this.sessionToken) {
      this.reset();
      this.sessionToken = next;
    }
  }
  reset() {
    this.modelId = null;
    this.epoch++;
    this.active?.abort();
    this.active = null;
    if (this.timer) clearTimeout(this.timer);
    this.timer = null;
    this.conversations = [];
    this.conversation = null;
    this.messages = [];
    this.input = '';
    this.run = null;
    this.busy = false;
    this.loading = false;
    this.error = '';
    this.state = '';
    this.usage = null;
    this.trimmed = false;
    this.nextCursor = null;
    this.messageCursor = null;
  }
  async list(more = false) {
    const e = this.epoch;
    try {
      const page = await nativeClient().listAiConversations({
        limit: 50,
        ...(more && this.nextCursor ? {
          cursor: this.nextCursor
        } : {})
      });
      if (e !== this.epoch) return;
      runInAction(() => {
        this.conversations = more ? [...this.conversations, ...page.items] : page.items;
        this.nextCursor = page.next_cursor;
      });
    } catch (error) {
      if (e === this.epoch) this.failure(error);
    }
  }
  async enter() {
    const e = this.epoch;
    await Promise.all([this.list(), RootStore.Get(NativeAiCatalogStore).loadModels()]);
    if (e !== this.epoch || !this.conversation) return;
    this.loading = true;
    try {
      await this.refreshMessages(e);
    } catch (error) {
      if (e === this.epoch) this.failure(error);
    } finally {
      if (e === this.epoch) runInAction(() => { this.loading = false; });
    }
  }
  async select(id: string) {
    if (this.active) {
      await this.stop();
    }
    this.epoch++;
    const e = this.epoch;
    if (this.timer) clearTimeout(this.timer);
    this.run = null;
    this.busy = false;
    this.error = '';
    this.trimmed = false;
    this.usage = null;
    this.loading = true;
    try {
      const conversation = await nativeClient().getAiConversation(id);
      if (e !== this.epoch) return;
      runInAction(() => {
        this.conversation = conversation;
        this.mode = conversation.mode;
        this.modelId = null;
      });
      await this.refreshMessages(e);
    } catch (error) {
      if (e === this.epoch) this.failure(error);
    } finally {
      if (e === this.epoch) runInAction(() => {
        this.loading = false;
      });
    }
  }
  async moreMessages() {
    if (!this.conversation || !this.messageCursor) return;
    const e = this.epoch;
    const id = this.conversation.id;
    try {
      const page = await nativeClient().listAiMessages(id, {
        cursor: this.messageCursor,
        limit: 100
      });
      if (e !== this.epoch) return;
      runInAction(() => {
        this.messages.push(...page.items);
        this.messageCursor = page.next_cursor;
      });
      await this.observeRunning(e);
    } catch (error) {
      if (e === this.epoch) this.failure(error);
    }
  }
  async observeRunning(e: number) {
    const last = this.messages.at(-1);
    if (!last || last.status !== 'running') {
      this.busy = false;
      return;
    }
    try {
      const run = await nativeClient().getAiRun(last.run_id);
      if (e !== this.epoch) return;
      runInAction(() => {
        this.run = run;
        this.busy = run.status === 'running';
        this.state = run.status;
      });
      if (run.status === 'running') this.timer = setTimeout(() => {
        if (e === this.epoch && this.conversation) void this.refreshMessages(e).catch(error => {
          if (e === this.epoch) this.failure(error);
        });
      }, 1200);else await this.refreshMessages(e, false);
    } catch (error) {
      if (e === this.epoch) this.failure(error);
    }
  }
  async refreshMessages(e = this.epoch, observe = true) {
    if (!this.conversation) return;
    const id = this.conversation.id;
    let cursor: string | undefined;
    const items: AiStoredMessage[] = [];
    do {
      const p = await nativeClient().listAiMessages(id, {
        limit: 100,
        ...(cursor ? {
          cursor
        } : {})
      });
      if (e !== this.epoch) return;
      items.push(...p.items);
      cursor = p.next_cursor ?? undefined;
    } while (cursor);
    const conversation = await nativeClient().getAiConversation(id);
    if (e !== this.epoch) return;
    runInAction(() => {
      this.conversation = conversation;
      this.messages = items;
      this.messageCursor = null;
      this.state = items.at(-1)?.status ?? '';
      this.usage = items.at(-1)?.usage ?? null;
    });
    if (observe) await this.observeRunning(e);
  }
  async newConversation(mode: 'chat' | 'notes' = this.mode) {
    if (this.active) await this.stop();
    this.epoch++;
    if (this.timer) clearTimeout(this.timer);
    this.timer = null;
    this.conversation = null;
    this.messages = [];
    this.run = null;
    this.busy = false;
    this.mode = mode;
    this.modelId = null;
    this.input = '';
    this.error = '';
    this.state = '';
    this.usage = null;
    this.trimmed = false;
    this.messageCursor = null;
  }
  async suggest(text: string) {
    await this.newConversation('chat');
    this.input = text;
  }
  failure(error: unknown) {
    this.error = error instanceof Error ? error.message : 'AI request failed';
  }
  async submit() {
    if (this.busy || !this.input.trim()) return;
    const catalog = RootStore.Get(NativeAiCatalogStore);
    if (!catalog.models?.enabled || !catalog.models.models.length || (this.modelId && !catalog.models.models.some(m => m.id === this.modelId))) {
      this.error = 'Select an available model before sending.'; return;
    }
    const modelId = this.modelId;
    const text = this.input;
    this.busy = true;
    this.error = '';
    this.state = 'starting';
    this.trimmed = false;
    this.usage = null;
    const e = ++this.epoch;
    this.run = null;
    const controller = new AbortController();
    this.active = controller;
    try {
      let c = this.conversation;
      if (!c) {
        c = await nativeClient().createAiConversation({
          mode: this.mode,
          title: ''
        });
        if (e !== this.epoch || controller.signal.aborted) return;
        runInAction(() => {
          this.conversation = c;
        });
      }
      const runId = crypto.randomUUID();
      const input = {
        run_id: runId,
        ...(modelId ? { model_id: modelId } : {}),
        text,
        expected_version: c.version,
        parameters: {}
      };
      let run: AiStoredRun;
      try {
        run = await nativeClient().createAiRun(c.id, input);
      } catch (error) {
        if (error instanceof TypeError) {
          run = await nativeClient().createAiRun(c.id, input);
        } else throw error;
      }
      if (e !== this.epoch) {
        void nativeClient().cancelAiRun(run.id).catch(() => {});
        return;
      }
      runInAction(() => {
        this.run = run;
        this.input = '';
        this.conversation = {
          ...c!,
          version: c!.version + 1
        };
      });
      await this.refreshMessages(e, false);
      if (e !== this.epoch) return;
      const response = await nativeClient().streamAiRun(run.id, controller.signal);
      await consumeConversationStream(response, event => {
        if (e !== this.epoch || controller.signal.aborted) return;
        runInAction(() => {
          const m = this.messages.find(m => m.id === run.assistant_message_id);
          if (event.type === 'delta' && m) m.content += event.data.text;else if (event.type === 'reasoning' && m) m.reasoning += event.data.text;else if (event.type === 'sources' && m) m.sources = event.data.sources;else if (event.type === 'context') this.trimmed = event.data.trimmed;else if (event.type === 'usage') this.usage = event.data;else if (event.type === 'done') {
            this.state = event.data.status;
            if (m) {
              m.status = event.data.status;
              m.finish_reason = event.data.finish_reason;
            }
          } else if (event.type === 'error') this.error = event.data.message;else if (event.type === 'start') this.state = 'running';
        });
      });
    } catch (error) {
      if (e === this.epoch && !controller.signal.aborted) { this.failure(error); void catalog.loadModels(); }
    } finally {
      if (e === this.epoch) {
        this.active = null;
        if (!this.conversation) this.busy = false;
        try {
          await this.refreshMessages(e);
          if (this.conversation) {
            const c = await nativeClient().getAiConversation(this.conversation.id);
            if (e === this.epoch) runInAction(() => {
              this.conversation = c;
            });
          }
          await this.list();
        } catch (error) {
          if (e === this.epoch) this.failure(error);
        }
      }
    }
  }
  async stop() {
    const e = ++this.epoch;
    const run = this.run;
    const controller = this.active;
    this.active = null;
    if (this.timer) clearTimeout(this.timer);
    this.timer = null;
    controller?.abort();
    this.state = 'cancelling';
    try {
      if (run) await nativeClient().cancelAiRun(run.id);
    } catch (error) {
      if (e === this.epoch) this.failure(error);
    } finally {
      if (e === this.epoch) {
        if (!this.conversation) {
          this.busy = false;
          this.state = 'cancelled';
          return;
        }
        await this.refreshMessages(e).catch(error => {
          this.failure(error);
          this.busy = false;
        });
        if (e === this.epoch) await this.list();
      }
    }
  }
  async rename(id: string, title: string) {
    const e = this.epoch;
    try {
      const current = await nativeClient().getAiConversation(id);
      const c = await nativeClient().renameAiConversation(id, {
        title,
        expected_version: current.version
      });
      if (e !== this.epoch) return;
      runInAction(() => {
        if (this.conversation?.id === id) this.conversation = c;
      });
      await this.list();
    } catch (error) {
      if (e === this.epoch) this.failure(error);
    }
  }
  async remove(id: string) {
    const e = this.epoch;
    try {
      const c = await nativeClient().getAiConversation(id);
      await nativeClient().deleteAiConversation(id, {
        expected_version: c.version
      });
      if (e !== this.epoch) return;
      if (this.conversation?.id === id) await this.newConversation();
      await this.list();
    } catch (error) {
      if (e === this.epoch) this.failure(error);
    }
  }
  leave() {
    this.epoch++;
    this.active?.abort();
    this.active = null;
    if (this.timer) clearTimeout(this.timer);
    this.timer = null;
    this.busy = false;
  }
}
