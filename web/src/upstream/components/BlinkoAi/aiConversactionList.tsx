import { RootStore } from '@/store';
import { NativeAiStore } from '@/store/nativeAiStore';
import { observer } from 'mobx-react-lite';
import { useState } from 'react';
import { Button, Input } from '@heroui/react';
import { Icon } from '@/components/Common/Iconify/icons';
export const AiConversactionList = observer(() => {
  const ai = RootStore.Get(NativeAiStore);
  const [editing, setEditing] = useState<string | null>(null);
  const [title, setTitle] = useState('');
  return <nav aria-label="AI conversations" className="flex flex-col gap-2 p-2">{ai.conversations.map(c => <div key={c.id} className="flex items-center gap-1 rounded-lg p-1 hover:bg-default-100">{editing === c.id ? <form onSubmit={e => {
        e.preventDefault();
        void ai.rename(c.id, title).then(() => setEditing(null));
      }}><Input aria-label="Conversation title" maxLength={200} value={title} onValueChange={setTitle} /><Button type="submit" size="sm" aria-label="Save conversation title">Save</Button></form> : <><Button variant={ai.conversation?.id === c.id ? 'flat' : 'light'} className="flex-1 min-w-0 justify-start truncate" onPress={() => void ai.select(c.id)}>{c.title || 'New conversation'}</Button><Button isIconOnly size="sm" variant="light" aria-label="Rename conversation" onPress={() => {
          setEditing(c.id);
          setTitle(c.title);
        }}><Icon icon="hugeicons:edit-02" width={18} /></Button><Button isIconOnly size="sm" variant="light" aria-label="Delete conversation" onPress={() => {
          if (window.confirm('Delete this conversation and its messages?')) void ai.remove(c.id);
        }}><Icon icon="hugeicons:delete-02" width={18} /></Button></>}</div>)}{ai.nextCursor && <Button variant="light" onPress={() => void ai.list(true)}>More conversations</Button>}</nav>;
});
