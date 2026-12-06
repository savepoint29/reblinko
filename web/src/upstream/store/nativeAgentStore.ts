import { makeAutoObservable, runInAction, observable } from 'mobx';
import {BlinkoClient} from '../../generated';
import { consumeAgentStream } from '../../agent-stream';
import type { AgentConversation, AgentStep, AgentToolDefinition, AgentRunDetails, AiStoredMessage, McpServerResponse, AgentCreateRunRequest } from '../../generated';
import { eventBus } from '@/lib/event';
import { RootStore } from './root';
import { NativeAiCatalogStore } from './nativeAiCatalogStore';
export const toolKey = (t: AgentToolDefinition) => JSON.stringify([t.source, t.name]);
export class NativeAgentStore {
    sid = 'NativeAgentStore';
    nextCursor: string | null = null;
    conversations: AgentConversation[] = [];
    conversation: AgentConversation | null = null;
    messages: AiStoredMessage[] = [];
    steps: AgentStep[] = [];
    tools: AgentToolDefinition[] = [];
    servers: McpServerResponse[] = [];
    deciding: string[] = [];
    selected: string[] = [];
    input = '';
    modelId: string | null = null;
    timezone = (()=>{try{return Intl.DateTimeFormat().resolvedOptions().timeZone || 'UTC';}catch{return 'UTC';}})();
    answering: string[]=[];
    private answerRequests=new Map<string,{request_id:string;expected_version:number;answer:string}>();
    ownsStream = false;
    busy = false;
    state = '';
    error = '';
    trimmed = false;
    run: AgentRunDetails | null = null;
    private timer: ReturnType<typeof setTimeout> | null = null;
    private epoch = 0;
    private controller = new AbortController();
    private token: string | null = null;
    private sessionClient: BlinkoClient;
    private runClient: BlinkoClient | null = null;
    private pending: {
        conversation: string;
        body: AgentCreateRunRequest;
    } | null = null;
    constructor() {
        try {
            this.token = JSON.parse(localStorage.getItem('blinkoToken') ?? 'null')?.token ?? null;
        }
        catch { }
        this.sessionClient = new BlinkoClient('', this.token ?? undefined);
        makeAutoObservable(this, { timer: false, epoch: false, controller: false, token: false, sessionClient: false, runClient: false, pending: observable.ref, answerRequests: false } as any, { autoBind: true });
        eventBus.on('user:signout', this.reset);
        eventBus.on('user:token', this.handleToken);
    }
    handleToken(data: {
        token?: string;
    } | null) { const token = data?.token ?? null; if (token !== this.token) {
        this.reset();
        this.token = token;
        this.sessionClient = new BlinkoClient('', token ?? undefined);
    } }
    reset() { const id=this.pending?.body.run_id ?? this.run?.run.id, client=this.runClient ?? this.sessionClient;
        if(id && (this.pending || this.run?.run.status==='running')) void client.cancelAgentRun(id,AbortSignal.timeout(5000)).catch(()=>{});
        this.runClient=null;
        if (this.timer)
        clearTimeout(this.timer); this.timer = null; this.epoch++; this.controller.abort(); this.controller = new AbortController(); this.conversations = []; this.nextCursor = null; this.conversation = null; this.messages = []; this.steps = []; this.deciding = []; this.answering=[]; this.answerRequests.clear(); this.tools = []; this.servers = []; this.selected = []; this.input = ''; this.modelId = null; this.busy = false; this.ownsStream = false; this.state = ''; this.error = ''; this.run = null; this.pending = null; this.trimmed = false; }
    leave() { this.reset(); }
    fail(error: unknown) { this.error = error instanceof Error ? error.message : 'Agent request failed'; }
    async enter() {
        const e = this.epoch, c = this.sessionClient, s = this.controller.signal;
        try {
            const [page, directory, mcp] = await Promise.all([c.listAgentConversations({ limit: 50 }, s), c.listAgentTools({capabilities_version:2},s), c.listMcpServers(), RootStore.Get(NativeAiCatalogStore).loadModels()]);
            if (e !== this.epoch)
                return;
            runInAction(() => { this.conversations = page.items; this.nextCursor = page.next_cursor; this.tools = [...directory.builtin, ...directory.remote]; this.servers = mcp.servers; this.selected = directory.builtin.filter(t => t.effect === 'read' || t.effect==='ask_user').map(toolKey); });
            if (page.items[0])
                await this.select(page.items[0].id);
        }
        catch (error) {
            if (e === this.epoch)
                this.fail(error);
        }
    }
    async more() { const e = this.epoch, c = this.sessionClient; if (!this.nextCursor)
        return; try {
        const page = await c.listAgentConversations({ limit: 50, cursor: this.nextCursor }, this.controller.signal);
        if (e === this.epoch)
            runInAction(() => { this.conversations = [...this.conversations, ...page.items.filter(x => !this.conversations.some(y => y.id === x.id))]; this.nextCursor = page.next_cursor; });
    }
    catch (error) {
        if (e === this.epoch)
            this.fail(error);
    } }
    async rename(title: string) { if (!this.conversation || this.busy)
        return; const e = this.epoch, c = this.sessionClient, conversation = this.conversation; try {
        const result = await c.renameAgentConversation(conversation.id, { title, expected_version: conversation.version }, this.controller.signal);
        if (e === this.epoch)
            runInAction(() => { this.conversation = result; this.conversations = this.conversations.map(x => x.id === result.id ? result : x); });
    }
    catch (error) {
        if (e === this.epoch)
            this.fail(error);
    } }
    async remove() { if (!this.conversation || this.busy)
        return; const e = this.epoch, c = this.sessionClient, conversation = this.conversation; try {
        await c.deleteAgentConversation(conversation.id, { expected_version: conversation.version }, this.controller.signal);
        if (e === this.epoch) {
            runInAction(() => { this.conversations = this.conversations.filter(x => x.id !== conversation.id); });
            await this.fresh();
        }
    }
    catch (error) {
        if (e === this.epoch)
            this.fail(error);
    } }
    async showSteps(id: string) { if (this.busy)
        return; const e = this.epoch, c = this.sessionClient; try {
        const steps = await c.listAgentSteps(id, this.controller.signal);
        if (e === this.epoch)
            runInAction(() => { this.steps = steps; });
    }
    catch (error) {
        if (e === this.epoch)
            this.fail(error);
    } }
    async discover(id: number) { const e = this.epoch, c = this.sessionClient; try {
        const tools = await c.discoverAgentTools(id, this.controller.signal);
        if(e!==this.epoch)return;
        const directory=await c.listMcpServers();
        if (e === this.epoch)
            runInAction(() => { this.tools = [...this.tools.filter(t => t.source.server_id !== id), ...tools]; this.servers=directory.servers; });
    }
    catch (error) {
        if (e === this.epoch)
            this.fail(error);
    } }
    toggle(t: AgentToolDefinition) { const k = toolKey(t); this.selected = this.selected.includes(k) ? this.selected.filter(x => x !== k) : [...this.selected, k]; }
    get stale() { return this.selected.some(k => !this.tools.some(t => toolKey(t) === k)); }
    async select(id: string) { const before = this.epoch, wasBusy = this.busy; if (this.timer)
        clearTimeout(this.timer); this.timer = null; if (this.busy)
        await this.stop(); if(this.epoch !== before + (wasBusy ? 1 : 0)) return; const e = ++this.epoch; this.controller.abort(); this.controller = new AbortController(); const c = this.sessionClient, s = this.controller.signal; this.pending = null; this.error = ''; try {
        const conversation = await c.getAgentConversation(id, s);
        if (e !== this.epoch)
            return;
        runInAction(() => { this.conversation = conversation; this.input = ''; this.steps = []; this.run = null; });
        await this.refresh(e, c, s);
        this.observe(e);
    }
    catch (error) {
        if (e === this.epoch)
            this.fail(error);
    } }
    observe(e: number) { if (e !== this.epoch || !this.busy)
        return; this.timer = setTimeout(() => { if (e === this.epoch)
        void this.refresh(e).then(() => this.observe(e)).catch(error => { if (e === this.epoch)
            this.fail(error); }); }, 1200); }
    async fresh() { const before = this.epoch, wasBusy = this.busy; if (this.timer)
        clearTimeout(this.timer); this.timer = null; if (this.busy)
        await this.stop(); if(this.epoch !== before + (wasBusy ? 1 : 0)) return; this.epoch++; this.controller.abort(); this.controller = new AbortController(); this.conversation = null; this.messages = []; this.steps = []; this.run = null; this.pending = null; this.input = ''; this.error = ''; this.state = ''; this.busy = false; this.modelId = null; this.selected = this.tools.filter(t => t.effect === 'read' || t.effect==='ask_user').map(toolKey); }
    async refresh(e: number, c = this.sessionClient, s = this.controller.signal) {
        if (!this.conversation)
            return;
        const id = this.conversation.id;
        let cursor: string | undefined;
        const messages: AiStoredMessage[] = [];
        do {
            const p = await c.listAgentMessages(id, { limit: 100, ...(cursor ? { cursor } : {}) }, s);
            if (e !== this.epoch)
                return;
            messages.push(...p.items);
            cursor = p.next_cursor ?? undefined;
        } while (cursor);
        const conversation = await c.getAgentConversation(id, s);
        if (e !== this.epoch)
            return;
        const last = messages.at(-1);
        const run = last ? await c.getAgentRun(last.run_id, s) : null;
        if (e !== this.epoch)
            return;
        const steps = run ? await c.listAgentSteps(run.run.id, s) : [];
        if (e !== this.epoch)
            return;
        runInAction(() => { this.conversations = [conversation, ...this.conversations.filter(x => x.id !== conversation.id)]; this.conversation = conversation; this.messages = messages; this.run = run; if(run?.timezone)this.timezone=run.timezone; this.steps = steps; this.state = run?.run.status ?? ''; this.busy = run?.run.status === 'running' && !(this.pending && !run.run.claimed); });
    }
    upsert(step: AgentStep) { const old = this.steps.find(x => x.id === step.id); if (!old)
        this.steps.push(step);
    else if (step.version >= old.version)
        this.steps = this.steps.map(x => x.id === step.id ? step : x); }
    async decide(step: AgentStep, decision: 'approve' | 'deny') {
        if (!this.ownsStream || this.deciding.includes(step.id))
            return;
        this.deciding.push(step.id);
        const e = this.epoch, c = this.sessionClient, s = this.controller.signal;
        try {
            const result = await c.decideAgentStep(step.id, { expected_version: step.version, decision }, s);
            if (e === this.epoch)
                runInAction(() => this.upsert(result));
        }
        catch (error) {
            if (e === this.epoch) {
                this.fail(error);
                if (this.run) {
                    try {
                        const steps = await c.listAgentSteps(this.run.run.id, s);
                        if (e === this.epoch)
                            runInAction(() => { this.steps = steps; });
                    }
                    catch { }
                }
            }
        }
        finally {
            if (e === this.epoch)
                runInAction(() => { this.deciding = this.deciding.filter(id => id !== step.id); });
        }
    }
    async answer(step:AgentStep,answer:string) {
        if(!this.ownsStream || this.run?.run.status!=='running' || step.state!=='awaiting_answer' || this.answering.includes(step.id) || Date.now()>=Date.parse(step.approval_expires_at))return;
        if(!answer.trim() || [...answer].length>2000){this.error='Answer must contain 1–2000 characters.';return;}
        let body=this.answerRequests.get(step.id);
        if(body && body.answer!==answer){this.error='Retry the original answer or refresh to see the accepted result.';return;}
        if(!body){body={request_id:crypto.randomUUID(),expected_version:step.version,answer};this.answerRequests.set(step.id,body);}
        const e=this.epoch,c=this.sessionClient,s=this.controller.signal;this.answering.push(step.id);
        try {const result=await c.answerAgentQuestion(step.id,body,s);if(e===this.epoch)runInAction(()=>{this.upsert(result);this.error='';});}
        catch(error){if(e===this.epoch){this.fail(error);if(this.run){try{const steps=await c.listAgentSteps(this.run.run.id,s);if(e===this.epoch)runInAction(()=>{this.steps=steps;});}catch{}}}}
        finally{if(e===this.epoch)runInAction(()=>{this.answering=this.answering.filter(id=>id!==step.id);});}
    }
    async submit() {
        const catalog = RootStore.Get(NativeAiCatalogStore);
        if (this.busy || (!this.pending && !this.input.trim()))
            return;
        const selectedTools = this.tools.filter(t => this.selected.includes(toolKey(t))), remote = selectedTools.filter(t => t.source.kind === 'remote');
        if (!this.pending && (selectedTools.length > 16 || remote.length > 12 || new Set(remote.map(t => t.source.server_id)).size > 2)) {
            this.error = 'Choose up to 16 tools, including at most 12 remote tools from two servers.';
            return;
        }
        if (!this.pending && (!catalog.models?.enabled || !catalog.models.models.length || (this.modelId && !catalog.models.models.some(m => m.id === this.modelId)) || this.stale || !this.selected.length)) {
            this.error = 'Select available tools and model.';
            return;
        }
        const e = this.epoch, c = this.sessionClient, s = this.controller.signal;
        this.busy = true;
        this.error = '';
        this.state = 'starting';
        this.runClient = c;
        const text = this.input, model = this.modelId, chosen = this.tools.filter(t => this.selected.includes(toolKey(t)));
        try {
            if (!this.conversation) {
                const conversation = await c.createAgentConversation({ title: '' }, s);
                if (e !== this.epoch)
                    return;
                runInAction(() => { this.conversation = conversation; });
            }
            if (!this.pending)
                this.pending = { conversation: this.conversation!.id, body: { capabilities_version:2, timezone:this.timezone, run_id: crypto.randomUUID(), text, expected_version: this.conversation!.version, model_id: model, parameters: {}, tools: { builtin: chosen.filter(t => t.source.kind === 'builtin').map(t => t.name) as AgentCreateRunRequest['tools']['builtin'], remote: chosen.filter(t => t.source.kind === 'remote').map(t => ({ server_id: t.source.server_id!, revision: t.source.revision!, name: t.name, fingerprint: t.source.fingerprint! })) } } };
            const run = await c.createAgentRun(this.pending.conversation, this.pending.body, s);
            if (e !== this.epoch)
                return;
            this.pending = null;
            runInAction(() => { this.run = run; this.input = ''; this.steps = []; });
            await this.refresh(e, c, s);
            if (e !== this.epoch)
                return;
            if (run.run.claimed || run.run.status !== 'running')
                return;
            this.ownsStream = true;
            await consumeAgentStream(await c.streamAgentRun(run.run.id, s), event => {
                if (e !== this.epoch || s.aborted)
                    return;
                runInAction(() => {
                    const message = this.messages.find(m => m.id === run.run.assistant_message_id);
                    if (event.type === 'delta' && message)
                        message.content += event.data.text;
                    else if (event.type === 'reasoning' && message)
                        message.reasoning += event.data.text;
                    else if (event.type === 'agent_phase')
                        this.state = event.data.phase;
                    else if (event.type === 'done')
                        this.state = event.data.status;
                    else if (event.type === 'error') {
                        try {this.error=JSON.parse(event.data.message).suggestion || event.data.message;}catch{this.error=event.data.message;}
                        if(event.data.code==='source_unavailable' && message){message.content='Summary source unavailable';message.reasoning='';}
                    }
                    else if (event.type === 'context')
                        this.trimmed = event.data.trimmed;
                    else if ('id' in event.data && 'arguments' in event.data)
                        this.upsert(event.data as AgentStep);
                });
            });
        }
        catch (error) {
            if (e === this.epoch && !s.aborted)
                this.fail(error);
        }
        finally {
            if (e === this.epoch) {
                this.ownsStream = false;
                try {
                    await this.refresh(e, c, s);
                }
                catch (error) {
                    if (e === this.epoch)
                        this.fail(error);
                }
                if (e === this.epoch) {
                    if (!this.run)
                        this.busy = false;
                    else
                        this.observe(e);
                }
            }
        }
    }
    async stop() { if (this.timer)
        clearTimeout(this.timer); this.timer = null; const e = ++this.epoch, run = this.run, c = this.runClient ?? this.sessionClient; this.controller.abort(); this.controller = new AbortController(); this.ownsStream = false; this.state = 'cancelling'; try {
        if (run)
            await c.cancelAgentRun(run.run.id, AbortSignal.timeout(5000));
    }
    catch (error) {
        if (e === this.epoch)
            this.fail(error);
    }
    finally {
        if (e === this.epoch) {
            this.busy = false;
            try {
                await this.refresh(e, c);
            }
            catch (error) {
                if (e === this.epoch)
                    this.fail(error);
            }
        }
    } }
    get canRetry() { return !!this.pending; }
}
