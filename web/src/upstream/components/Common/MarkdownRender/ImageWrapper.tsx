import {resourceCatalogPath} from '../../../../upstream-api/resources';
import {useLazyResourceUrl} from '../../../../upstream-api/resource-hooks';
import { Image } from '@heroui/react';
import { PhotoProvider, PhotoView } from 'react-photo-view';

interface ImageWrapperProps {
  src?: string;
  'data-catalog-path'?: string;
  width?: number | string;
  height?: number | string;
  alt?: string;
}

export const ImageWrapper = ({ src = '', width, height, alt, 'data-catalog-path':catalogPath }: ImageWrapperProps) => {
  if(catalogPath && resourceCatalogPath(catalogPath))src=catalogPath;
  const local=!!resourceCatalogPath(src);
  const resolved=useLazyResourceUrl(src);
  const displaySrc=resolved.url;
  const props = { width, height, alt }
  if (!src) return null;
  if(resolved.error)return <span role="alert">图片加载失败</span>;
  
  return (
    <div ref={resolved.ref} className='markdown-image-wrapper w-full'>
      <PhotoProvider>
        <PhotoView src={displaySrc} >
          <Image src={displaySrc} {...props}
            classNames={{
              wrapper: '!max-w-fit !m-auto',
            }} className='w-full max-h-[200px] object-cover' />
        </PhotoView>
      </PhotoProvider>
    </div>
  );
}; 