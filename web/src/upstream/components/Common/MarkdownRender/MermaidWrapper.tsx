import React, { useEffect, useId, useState } from 'react';
import mermaid from 'mermaid';
import { PhotoProvider, PhotoView } from 'react-photo-view';

interface MermaidWrapperProps {
  content: string;
}

let mermaidInitialized = false;

export const MermaidWrapper: React.FC<MermaidWrapperProps> = ({ content }) => {
  const rawId = useId();
  const [svgUrl, setSvgUrl] = useState<string>('');

  useEffect(() => {
    let active = true;
    let objectUrl = '';

    if (!mermaidInitialized) {
      mermaid.initialize({
        startOnLoad: false,
        theme: 'neutral',
        securityLevel: 'strict',
      });
      mermaidInitialized = true;
    }

    const renderId = `mermaid-${rawId.replace(/[^a-zA-Z0-9_-]/g, '')}`;
    Promise.resolve()
      .then(() => mermaid.render(renderId, content))
      .then(({ svg }) => {
        if (!active) return;
        const svgBlob = new Blob([svg], { type: 'image/svg+xml' });
        objectUrl = URL.createObjectURL(svgBlob);
        setSvgUrl(objectUrl);
      })
      .catch((e) => {
        if (active) {
          console.error('Mermaid render error:', e);
        }
      });

    return () => {
      active = false;
      if (objectUrl) {
        URL.revokeObjectURL(objectUrl);
      }
    };
  }, [content, rawId]);

  return (
    <div className="mermaid-wrapper">
      {svgUrl && (
        <PhotoProvider>
          <PhotoView src={svgUrl}>
            <img src={svgUrl} alt="mermaid diagram" style={{ width: '100%' }} />
          </PhotoView>
        </PhotoProvider>
      )}
    </div>
  );
};