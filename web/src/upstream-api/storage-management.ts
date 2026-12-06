import { currentToken } from './client';
export type StorageVendor = 'aws' | 'r2' | 'minio' | 'other';
export type AddressingStyle = 'path' | 'virtual';
export interface StorageTemplate { vendor: StorageVendor; region: string; addressing_style: AddressingStyle; r2: boolean }
export interface StorageManagementResource { id: number; account_id: number | null; note_id: number | null;note_ids?:number[]; path: string; size: string; type:string;created_at:string;updated_at:string; storage_state: string; association: string; body_reference_count: number; profile?: string; key?: string; bucket?: string | null }
export interface StorageManagementReport { inventory: {profile: string; error?: string; objects?: {profile: string; bucket: string; key: string; size: number; state: string}[]}[]; usage: {profile: string; count: number; bytes: string}[]; resources: StorageManagementResource[]; failed_cleanup: { id: string; profile: string; key: string; cleanup_state: string }[]; limit: number; truncated: boolean; object_inventory_scanned: boolean; read_only: boolean }
async function request<T>(path: string, init?: RequestInit): Promise<T> {
 const token = currentToken();
 const res = await fetch(path, { ...init, headers: { ...(token ? { Authorization: `Bearer ${token}` } : {}), 'Content-Type': 'application/json' } });
 if (!res.ok) throw new Error(`Storage request failed (${res.status})`);
 return res.json();
}
export const storageTemplates = () => request<{templates: StorageTemplate[]}>('/api/v2/storage/templates');
export const storageManagement = (profile?: string) => request<StorageManagementReport>(`/api/v2/storage/management?limit=100${profile ? `&profile=${encodeURIComponent(profile)}` : ''}`);
export const storageProbe = (id: string) => request<{success: boolean; steps: Record<string, string | boolean>}>(`/api/v2/storage/test/${encodeURIComponent(id)}`, {method:'POST'});
export const cleanupStorageProbe = (id: string) => request<{id: string; cleanup_state: string}>(`/api/v2/storage/probes/${encodeURIComponent(id)}/cleanup`, {method:'POST'});
