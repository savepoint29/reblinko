import ReactMarkdown from 'react-markdown';
import remarkGfm from 'remark-gfm';
// Model output does not inherit trusted note HTML/diagram execution capabilities.
export function NativeAiMarkdown({
  content
}: {
  content: string;
}) {
  return <div className="markdown-body"><ReactMarkdown skipHtml remarkPlugins={[remarkGfm]} components={{
      img: ({
        alt
      }) => <span>{alt ?? 'Image'}</span>,
      a: ({
        href,
        children
      }) => <a href={href} target="_blank" rel="noopener noreferrer">{children}</a>
    }}>{content}</ReactMarkdown></div>;
}
