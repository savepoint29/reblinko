import { nativeClient } from './client';
import { toUser } from './conversions';
export async function login(username: string, password: string) { const r=await nativeClient().login({name:username,password});return {user:toUser(r.user),token:r.token}; }
export async function profile() { const r=await nativeClient().getProfile();return {user:toUser(r.user)}; }
export async function logout() { await nativeClient().logout(); }
