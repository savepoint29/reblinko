import React, {useState} from 'react';
import { DragDropContext, Draggable, Droppable } from 'react-beautiful-dnd-next';
import { FileType } from '../Editor/type';
import { api } from '@/lib/trpc';

type DraggableFileGridProps = {
  files: FileType[];
  noteId?:number;
  preview?: boolean;
  columns?: number;
  onReorder?: (newFiles: FileType[]) => void;
  type: 'image' | 'other';
  className?: string;
  renderItem?: (file: FileType) => React.ReactNode;
};

export const DraggableFileGrid = ({
  files,
  noteId,
  preview = false,
  onReorder,
  type,
  className,
  renderItem
}: DraggableFileGridProps) => {
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState('');
  const handleDragEnd = async (result: any) => {
    if (saving) return;
    if (!result.destination) return;
    
    const { source, destination } = result;
    const filteredFiles = files.filter(i => i.previewType === type);
    const allFiles = Array.from(files);
    
    const [reorderedItem] = filteredFiles.splice(source.index, 1);
    if (reorderedItem) {
      filteredFiles.splice(destination.index, 0, reorderedItem);
      
      const newFiles = allFiles.map(file => {
        if (file.previewType === type) {
          return filteredFiles.shift() || file;
        }
        return file;
      });

      setSaving(true);
      setError('');
      try {
        if(noteId)await api.notes.updateAttachmentsOrder.mutate({
          note_id:noteId,
          attachments: newFiles.map((file, index) => ({
            path: file.uploadPromise?.value,
            sortOrder: index
          }))
        });
        onReorder?.(newFiles);
      } catch (error) {
        setError(error instanceof Error ? error.message : '附件排序保存失败');
      } finally {
        setSaving(false);
      }
    }
  };

  return (
    <>
    {error && <div role="alert">{error}</div>}
    {saving && <div role="status">正在保存附件顺序</div>}
    <DragDropContext onDragEnd={handleDragEnd}>
      <Droppable droppableId={type} direction="horizontal">
        {(provided, snapshot) => (
          <div
            ref={provided.innerRef}
            {...provided.droppableProps}
            className={`${className} ${snapshot.isDraggingOver ? 'bg-hover/50' : ''}`}
          >
            {files.filter(i => i.previewType === type).map((file, index) => (
              <Draggable
                key={`${file.name}-${index}`}
                draggableId={`${file.name}-${index}`}
                index={index}
                isDragDisabled={preview || saving || files.some(file => !file.uploadPromise?.value)}
              >
                {(provided, snapshot) => (
                  <div
                    ref={provided.innerRef}
                    {...provided.draggableProps}
                    {...provided.dragHandleProps}
                    style={{
                      ...provided.draggableProps.style,
                      opacity: snapshot.isDragging ? 0.5 : 1,
                    }}
                  >
                    {renderItem?.(file)}
                  </div>
                )}
              </Draggable>
            ))}
            {provided.placeholder}
          </div>
        )}
      </Droppable>
    </DragDropContext>
    </>
  );
}; 