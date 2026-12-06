import { nativeClient } from '../../../../upstream-api';
import { useDropzone } from "react-dropzone";
import { Button } from "@heroui/react";
import { Icon } from '@/components/Common/Iconify/icons';
import { useState } from "react";
import { useTranslation } from "react-i18next";
import axios from "axios";
import { RootStore } from "@/store";
import { ToastPlugin } from "@/store/module/Toast/Toast";
import { BlinkoStore } from "@/store/blinkoStore";
import { observer } from "mobx-react-lite";
import { getBlinkoEndpoint } from "@/lib/blinkoEndpoint";
import axiosInstance from "@/lib/axios";
type IProps = {
  onUpload?: ({ filePath, fileName }) => void
  children?: React.ReactNode
  acceptImage?: boolean
}

export const UploadFileWrapper = observer(({ onUpload, children, acceptImage = false }: IProps) => {
  const { t } = useTranslation()
  const [isLoading, setIsLoading] = useState(false)
  const blinko = RootStore.Get(BlinkoStore)
  const {
    getRootProps,
    getInputProps,
    open
  } = useDropzone({
    multiple: false,
    noClick: true,
    accept: acceptImage ? {
      'image/*': ['.jpeg', '.jpg', '.png', '.gif', '.webp']
    } : undefined,
    onDrop: async acceptedFiles => {
      setIsLoading(true)
      try {
        const file = acceptedFiles[0]!
        const data=await nativeClient().uploadResource({name:file.name,type:file.type},file);
        onUpload?.({filePath:data.path,fileName:data.name});
      } catch (error) {
        RootStore.Get(ToastPlugin).error(error.message);
      } finally {
        setIsLoading(false)
      }
    }
  });

  return <div {...getRootProps()}>
    <input {...getInputProps()} />
    {children ?
      <div onClick={open}>{children}</div>
      : <Button

        onPress={open}
        isLoading={isLoading}
        color='primary'
        startContent={<Icon icon="tabler:upload" width="24" height="24" />}
      >
        {t('upload')}
      </Button>}
  </div>
})
