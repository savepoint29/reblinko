import { useState } from "react";
import { Button, InputOtp } from "@heroui/react";
import { useTranslation } from "react-i18next";
import { Icon } from '@/components/Common/Iconify/icons';
import { RootStore } from "@/store";
import { DialogStore } from "@/store/module/Dialog";

interface TwoFactorModalProps {
  onConfirm: (code: string) => Promise<void> | void;
  isLoading: boolean;
}

export function TwoFactorModal({ onConfirm, isLoading }: TwoFactorModalProps) {
  const { t } = useTranslation();
  const [code, setCode] = useState("");
  const [submitting, setSubmitting] = useState(false);

  const submit = async (value: string) => {
    const trimmed = value.trim();
    if (trimmed.length !== 6 || submitting) return;
    setSubmitting(true);
    try {
      await onConfirm(trimmed);
    } finally {
      setSubmitting(false);
    }
  };

  return (
    <div className="flex flex-col items-center justify-center gap-1 py-10">
      <Icon icon="hugeicons:authorized" width="30" height="30" />
      <p className="text-xl font-bold">
        {t('enter-code-shown-on-authenticator-app')}
      </p>
      <div className="text-desc text-xs text-center">{t('open-your-third-party-authentication-app-and-enter-the-codeshown-on-screen')}</div>
      <InputOtp
        className="mt-2"
        length={6}
        radius="lg"
        size="lg"
        value={code}
        onValueChange={setCode}
        onComplete={(value) => {
          setCode(value);
          void submit(value);
        }}
      />
      <Button
        className="mt-4"
        color="primary"
        isLoading={isLoading || submitting}
        isDisabled={code.trim().length !== 6}
        onPress={() => void submit(code)}
      >
        {t('sign-in')}
      </Button>
    </div>
  );
}

export const ShowTwoFactorModal = (onConfirm: (code: string) => Promise<void> | void, isLoading: boolean) => {
  RootStore.Get(DialogStore).setData({
    isOpen: true,
    size: 'lg',
    content: <TwoFactorModal onConfirm={onConfirm} isLoading={isLoading} />
  });
};

