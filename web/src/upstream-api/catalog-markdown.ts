import {resourceCatalogPath} from './resources';
type Node={type:string,url?:string,identifier?:string,data?:{hProperties?:Record<string,unknown>},children?:Node[]};
/** Preserve AST identities before HAST encodes URIs, including reference links. */
export function preserveCatalogImagePaths(){
 return (root:Node)=>{
  const nodes:Node[]=[],pending=[root],definitions=new Map<string,string>();
  while(pending.length){const node=pending.pop()!;nodes.push(node);if(node.type==='definition'&&node.identifier&&node.url)definitions.set(node.identifier.toLowerCase(),node.url);if(node.children)pending.push(...node.children);}
  for(const node of nodes){
   const url=node.url??(node.identifier?definitions.get(node.identifier.toLowerCase()):undefined);
   if(!url||!['image','link','definition','imageReference','linkReference'].includes(node.type))continue;
   const path=resourceCatalogPath(url);
   if(path)node.data={...node.data,hProperties:{...node.data?.hProperties,'data-catalog-path':path}};
  }
 };
}
/** rehypeRaw normalizes data-* HAST names; React props use the hyphenated form. */
export function catalogPathFromProperties(properties:Record<string,unknown>|undefined):string|undefined {
 const value=properties?.dataCatalogPath??properties?.['data-catalog-path'];
 return typeof value==='string'?resourceCatalogPath(value):undefined;
}
