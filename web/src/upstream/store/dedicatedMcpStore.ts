import { makeAutoObservable } from 'mobx';
import { mcpApi, type McpInput } from '../../upstream-api/mcp';
import type { McpServer } from '../../upstream-api/mcp';
export type { McpServer } from '../../upstream-api/mcp';
// This store never initializes AI settings or the deferred tool invocation APIs.
export class DedicatedMcpStore {
  sid = 'DedicatedMcpStore';
  error: string | null = null;
  loading = false;
  mcpServers = { value: [] as McpServer[], call: async () => {
    this.loading = true; this.error = null;
    try { this.mcpServers.value = await mcpApi.list(); }
    catch (error) { this.error = error instanceof Error ? error.message : 'Failed to load MCP servers'; }
    finally { this.loading = false; }
  } };
  mcpConnectionStatus = { value: [] as { serverId: number; isConnected: boolean; toolCount: number }[] };
  createMcpServer = { call: async (input: McpInput) => { const server = await mcpApi.create(input); this.mcpServers.value.push(server); } };
  updateMcpServer = { call: async (input: McpInput & {id: number}) => { const server = await mcpApi.update(input.id, input); this.mcpServers.value = this.mcpServers.value.map(row => row.id === server.id ? server : row); this.mcpConnectionStatus.value = this.mcpConnectionStatus.value.filter(row => row.serverId !== server.id); } };
  deleteMcpServer = { call: async (id: number) => { await mcpApi.delete(id); this.mcpServers.value = this.mcpServers.value.filter(row => row.id !== id); this.mcpConnectionStatus.value = this.mcpConnectionStatus.value.filter(row => row.serverId !== id); } };
  toggleMcpServer = { call: async (id: number, enabled: boolean) => {
    const row = this.mcpServers.value.find(row => row.id === id);
    if (!row) throw new Error('MCP server no longer exists');
    await this.updateMcpServer.call({ id, name: row.name, url: row.url, type: row.type, isEnabled: enabled });
  } };
  testMcpConnection = { call: async (id: number) => {
    this.mcpConnectionStatus.value = this.mcpConnectionStatus.value.filter(row => row.serverId !== id);
    const result = await mcpApi.probe(id);
    this.mcpConnectionStatus.value.push({ serverId: id, isConnected: true, toolCount: result.toolCount });
    return result;
  } };
  constructor() { makeAutoObservable(this); }
}
