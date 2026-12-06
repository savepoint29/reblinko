import { observer } from 'mobx-react-lite';
import React, { useEffect, useRef } from 'react';

interface PluginRenderProps {
  content: (data?: any) => HTMLElement;
  data?: any;
}

export const PluginRender: React.FC<PluginRenderProps> = observer(({ content, data }) => {
  const containerRef = useRef<HTMLDivElement | null>(null);

  useEffect(() => {
    const container = containerRef.current;
    let contentElement: HTMLElement | null = null;
    if (container) {
      // Clear previous content
      container.innerHTML = '';
      // Add new content with data
      contentElement = content(data);
      container.appendChild(contentElement);
    }

    // Clean up on unmount or before re-render
    return () => {
      if (contentElement) {
        contentElement.dispatchEvent(new Event('blinko:unmount'));
      }
      if (container) {
        container.innerHTML = '';
      }
    };
  }, [content, data]);

  return <div ref={containerRef} />;
})