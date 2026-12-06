import { BlinkoClient } from '../generated';
export function currentToken(): string|undefined {
 let token: string|undefined;
 try { const raw=JSON.parse(localStorage.getItem('blinkoToken') || 'null');token=raw?.token; } catch { /* invalid local session remains anonymous */ }
 return token;
}
export function nativeClient(): BlinkoClient {
 return new BlinkoClient('',currentToken());
}
