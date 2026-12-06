import { nativeClient } from './client';
import type { McpServerResponse, McpServerUpdate } from '../generated';
export interface McpServer {
  id: number; name: string; url: string; type: 'streamable-http'; isEnabled: boolean; hasToken: boolean;
  description?: string; command?: string; args?: string[]; env?: Record<string,string>; headers?: Record<string,string>;
}
export interface McpInput {
  name: string; url?: string; type: string; isEnabled: boolean; description?: string;
  command?: string; args?: string[]; env?: Record<string,string>; headers?: Record<string,string>;
}
export function projectMcpServer(row: McpServerResponse): McpServer {
  if (row.transport !== 'streamable-http') throw new Error('Unsupported MCP transport: ' + row.transport);
  return { id: row.id, name: row.name, url: row.url, type: 'streamable-http', isEnabled: row.enabled, hasToken: row.has_token };
}
export function parseMcpHeaders(raw: string): Record<string,string> | undefined {
  if (!raw.trim()) return undefined;
  let value: unknown;
  try { value = JSON.parse(raw); } catch { throw new Error('HTTP headers must be valid JSON'); }
  if (!value || Array.isArray(value) || typeof value !== 'object' || Object.values(value).some(v => typeof v !== 'string')) throw new Error('HTTP headers must be a JSON object of strings');
  return value as Record<string,string>;
}
export function mcpRequest(input: McpInput): McpServerUpdate {
  if (input.type !== 'streamable-http') throw new Error('Native MCP supports Streamable HTTP only; stdio and SSE are unavailable');
  if (input.description?.trim()) throw new Error('Native MCP does not support descriptions');
  const name = input.name.trim(), url = input.url?.trim();
  if (!name || !url) throw new Error('Name and URL are required');
  let endpoint: URL;
  try { endpoint = new URL(url); } catch { throw new Error('Invalid MCP URL'); }
  if (!['http:', 'https:'].includes(endpoint.protocol) || endpoint.username || endpoint.password) throw new Error('MCP URL must use HTTP(S) without credentials');
  const request: McpServerUpdate = { name, url, enabled: input.isEnabled };
  if (input.headers !== undefined) {
    if (!input.headers || Array.isArray(input.headers) || typeof input.headers !== 'object' || Object.values(input.headers).some(value => typeof value !== 'string')) throw new Error('HTTP headers must be a JSON object of strings');
    const keys = Object.keys(input.headers);
    if (keys.some(key => key.toLowerCase() !== 'authorization') || keys.length > 1) throw new Error('Native MCP supports only an Authorization Bearer header');
    if (!keys.length) request.token = '';
    else {
      const match = /^Bearer (.+)$/i.exec(input.headers[keys[0]]);
      if (!match || !match[1].trim()) throw new Error('Authorization must contain a Bearer token');
      request.token = match[1];
    }
  }
  return request;
}
export const mcpApi = {
  async list() { return (await nativeClient().listMcpServers()).servers.map(projectMcpServer); },
  async create(input: McpInput) { return projectMcpServer(await nativeClient().createMcpServer(mcpRequest(input))); },
  async update(id: number, input: McpInput) { return projectMcpServer(await nativeClient().updateMcpServer(id, mcpRequest(input))); },
  async delete(id: number) { await nativeClient().deleteMcpServer(id); },
  async probe(id: number) { const { tools } = await nativeClient().discoverMcpTools(id); return { success: true, toolCount: tools.length, tools }; },
};
