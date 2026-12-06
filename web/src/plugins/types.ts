import type { ReactNode } from 'react';
import type {
  CardFooterSlot,
  DialogOptions,
  EditorFooterSlot,
  RightClickMenu,
  ToolbarIcon,
} from '../upstream/store/plugin/pluginApiStore';

export type PluginPermission =
  | 'ui:toolbar'
  | 'ui:editor-footer'
  | 'ui:card-footer'
  | 'ui:context-menu'
  | 'ui:dialog'
  | 'editor:write'
  | 'storage:plugin'
  | 'theme:apply';

export interface BlinkoPluginManifest {
  id: string;
  name: string;
  version: string;
  description: string;
  author: string;
  icon: string;
  permissions: readonly PluginPermission[];
  defaultEnabled?: boolean;
  hasSettings?: boolean;
}

export interface PluginStorageApi {
  get<T = unknown>(docKey: string): Promise<T | null>;
  set(docKey: string, value: unknown): Promise<void>;
  remove(docKey: string): Promise<void>;
  listKeys(): Promise<string[]>;
}

export interface PluginEditorApi {
  getText(): string;
  insertText(markdown: string): boolean;
  replaceText(markdown: string): boolean;
}

export interface PluginUiApi {
  addToolbarIcon(options: ToolbarIcon): void;
  addEditorFooterSlot(options: EditorFooterSlot): void;
  addCardFooterSlot(options: CardFooterSlot): void;
  addRightClickMenu(options: RightClickMenu): void;
  showDialog(options: DialogOptions): void;
  closeDialog(): void;
  closeToolbarContent(name: string): void;
  toastSuccess(message: string): void;
  toastError(message: string): void;
}

export interface BlinkoPluginContext {
  readonly pluginId: string;
  readonly storage: PluginStorageApi;
  readonly editor: PluginEditorApi;
  readonly ui: PluginUiApi;
  onDispose(cleanup: () => void): void;
}

export interface BlinkoPluginDefinition {
  manifest: BlinkoPluginManifest;
  activate(ctx: BlinkoPluginContext): void | Promise<void>;
  deactivate?(): void | Promise<void>;
  renderSettings?(ctx: BlinkoPluginContext): ReactNode;
}
