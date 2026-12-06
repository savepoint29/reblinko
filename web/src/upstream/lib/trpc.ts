// Frozen call syntax, generated native HTTP exclusively. Enabled domains are typed.
import {nativeApi} from '../../upstream-api';
type DeferredProcedure={query:(...args:unknown[])=>Promise<any>;mutate:(...args:unknown[])=>Promise<any>};
function deferred(domain:string):Record<string,DeferredProcedure>{return new Proxy({}, {get:(_target,key:string)=>{const reject=async(..._args:unknown[]):Promise<any>=>{throw new Error(`Unavailable capability: ${domain}.${key}`)};return {query:reject,mutate:reject}}});}
export const api={...nativeApi,notes:{...nativeApi.notes,relatedNotes:deferred('ai.relatedNotes')['call']},public:{...nativeApi.public,linkPreview:deferred('linkPreview')['call'],musicMetadata:deferred('musicMetadata')['call'],siteInfo:deferred('hub.siteInfo')['call'],serverVersion:deferred('legacyVersion')['call']},ai:deferred('ai'),conversation:deferred('conversation'),message:deferred('message'),aiTask:deferred('aiTask'),plugin:deferred('plugin'),follows:deferred('follows'),notifications:deferred('notifications'),task:deferred('task'),mcpServers:deferred('legacyMcp')};
export const streamApi=api;
export const reinitializeTrpcApi=()=>({api,streamApi});
