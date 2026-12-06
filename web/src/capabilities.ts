/** Product availability only. Server ownership/role checks are authoritative. */
export type CapabilityId = 'auth' | 'notes' | 'settings' | 'resources' | 'analytics' | 'fonts' | 'mcp' | 'ai' | 'plugins' | 'oauth' | 'hub' | 'notifications' | 'rss';
export type CapabilitySet = Readonly<Record<CapabilityId, boolean>>;
export const capabilities: CapabilitySet = Object.freeze({auth:true, notes:true, settings:true, resources:true, analytics:true, fonts:true, mcp:true, ai:true, plugins:true, oauth:true, hub:false, notifications:false, rss:false});
export function isCapabilityEnabled(set: CapabilitySet, id: CapabilityId): boolean { return set[id] === true; }
export function canEnterRoute(set: CapabilitySet, required: readonly CapabilityId[]): boolean { return required.every(id => isCapabilityEnabled(set,id)); }
export const routeRequirements: Readonly<Record<string, readonly CapabilityId[]>> = Object.freeze({ '/':['notes'], '/signin':['auth'], '/signup':['auth'], '/all':['notes'], '/detail':['notes'], '/share':['notes'], '/review':['notes'], '/quicknote':['notes'], '/settings':['settings'], '/resources':['resources'], '/analytics':['analytics'], '/ai':['ai'], '/ai-share':['ai'], '/quickai':['ai'], '/quicktool':['ai'], '/plugin':['plugins'], '/hub':['hub'], '/oauth-callback':['oauth'] });
export function isRouteEnabled(location: string, set: CapabilitySet = capabilities): boolean {
 const url = new URL(location, 'http://blinko.local');
 if(['/ai-share','/quickai','/quicktool'].some(p=>url.pathname===p||url.pathname.startsWith(p+'/')))return false;
 if(url.pathname === '/share' || url.pathname === '/share/')return false;
 const key = url.pathname === '/' ? '/' : '/' + url.pathname.split('/')[1];
 const required = routeRequirements[key];
 if (!required || !canEnterRoute(set,required)) return false;
 const view = url.searchParams.get('path');
 if (view && ['ai','quickai','quicktool','hub','plugin','oauth-callback'].includes(view)) return false;
 return true;
}

export const nativeAiFeatures = Object.freeze({chat:true,writing:true,notes:true,tools:false,automation:false,online:false,sharing:false,multimodal:false});
