import { useEffect, useState } from 'react';
import { observer } from 'mobx-react-lite';
import { Button } from '@heroui/react';
import { motion } from 'framer-motion';
import { RootStore } from '@/store';
import { NativeAiStore } from '@/store/nativeAiStore';
import { UserStore } from '@/store/user';
import { AiInput } from '@/components/BlinkoAi/aiInput';
import { BlinkoChatBox } from '@/components/BlinkoAi/aiChatBox';
import { AiConversactionList } from '@/components/BlinkoAi/aiConversactionList';
import { Icon } from '@/components/Common/Iconify/icons';
import { useNavigate, useSearchParams } from 'react-router-dom';
import { NativeAgentWorkspace } from '@/components/BlinkoAi/Agent/NativeAgentWorkspace';
const AIPage = observer(() => {
  const ai = RootStore.Get(NativeAiStore);
  const user = RootStore.Get(UserStore);
  const navigate = useNavigate();
  const [history, setHistory] = useState(false);
  const [params,setParams] = useSearchParams();
  const agent = params.get("mode") === "agent";
  useEffect(() => {
    if (!agent) void ai.enter();
    return () => ai.leave();
  }, [ai, agent]);
  return <section className="flex flex-col h-full w-full max-w-6xl mx-auto p-2 pt-16 pb-20 md:p-4 gap-3" data-testid="native-ai-workspace"><header className="flex flex-wrap items-center gap-2"><h1 className="text-xl font-semibold flex-1">AI assistant</h1>{!agent && <><Button size="sm" variant="light" onPress={() => setHistory(!history)} startContent={<Icon icon="hugeicons:chatting-01" width={18} />}>Conversations</Button><Button size="sm" variant="flat" aria-label="New conversation" onPress={() => void ai.newConversation()}>New</Button></>}{user.isSuperAdmin && <Button size="sm" variant="light" onPress={() => navigate('/settings?section=ai')}>AI settings</Button>}</header><div className="flex flex-wrap gap-2"><Button size="sm" variant={!agent && ai.mode === 'chat' ? 'solid' : 'flat'} onPress={() => {
        setParams({}); if (ai.mode !== 'chat') void ai.newConversation('chat');
      }}>Chat</Button><Button size="sm" variant={!agent && ai.mode === 'notes' ? 'solid' : 'flat'} onPress={() => {
        setParams({}); if (ai.mode !== 'notes') void ai.newConversation('notes');
      }}>Ask notes</Button><Button size="sm" variant={agent ? "solid" : "flat"} onPress={() => setParams({mode:"agent"})}>Agent</Button>{!agent && <span className="text-xs self-center text-default-500" data-testid="ai-run-state">{ai.state}</span>}</div>{agent ? <NativeAgentWorkspace /> : <div className="flex flex-1 min-h-0 gap-3"><aside className={`${history ? 'block' : 'hidden md:block'} w-64 max-w-[60vw] shrink-0 overflow-auto border-r border-divider`}><AiConversactionList /></aside><div className="flex flex-col flex-1 min-w-0 min-h-0">{ai.messages.length ? <BlinkoChatBox /> : <motion.div initial={{
          opacity: 0
        }} animate={{
          opacity: 1
        }} className="flex-1 flex flex-col items-center justify-center text-center gap-4 py-12"><h2 className="text-2xl font-semibold">Welcome to Blinko AI</h2><p className="text-default-500">Chat, write, or explore your notes.</p><div className="flex gap-2 flex-wrap justify-center">{['Help me write clearly', 'Translate this text', 'Summarize my ideas'].map(t => <Button key={t} variant="light" onPress={() => ai.input = t}>{t}</Button>)}</div></motion.div>}{ai.trimmed && <p className="text-xs text-warning">Older complete turns were omitted to fit the context budget.</p>}{ai.usage && <p className="text-xs text-default-500">Tokens: {ai.usage.input_tokens ?? '?'} in · {ai.usage.output_tokens ?? '?'} out</p>}{ai.error && <p role="alert" className="text-danger text-sm p-2">{ai.error}</p>}{ai.loading && <p role="status">Loading…</p>}<AiInput /></div></div>}</section>;
});
export default AIPage;
