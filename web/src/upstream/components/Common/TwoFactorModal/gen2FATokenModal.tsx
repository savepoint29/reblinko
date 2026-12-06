import { useState } from "react";
import { Button, Input, InputOtp } from "@heroui/react";
import { useTranslation } from "react-i18next";
import { Icon } from '@/components/Common/Iconify/icons';
import { RootStore } from "@/store";
import { DialogStore } from "@/store/module/Dialog";
import { QRCodeSVG } from "qrcode.react";
import { ToastPlugin } from "@/store/module/Toast/Toast";
import { UserStore } from "@/store/user";
import { nativeClient } from "../../../../upstream-api/client";

interface TwoFactorModalProps {
  qrCodeUrl: string;
  totpSecret: string;
  onSuccess?: () => void;
}

export function Gen2FATokenModal({ qrCodeUrl, totpSecret, onSuccess }: TwoFactorModalProps) {
  const { t } = useTranslation();
  const [totpToken, setTotpToken] = useState("");
  const [currentPassword, setCurrentPassword] = useState("");
  const [loading, setLoading] = useState(false);

  const verify = async (codeOverride?: string) => {
    const code = (codeOverride ?? totpToken).trim();
    if (code.length !== 6 || loading) return;
    setLoading(true);
    try {
      const result = await nativeClient().enableTwoFactor({
        secret: totpSecret,
        code,
        current_password: currentPassword || null,
      });
      const userStore = RootStore.Get(UserStore);
      if (userStore.tokenData.value) {
        userStore.tokenData.save({
          ...userStore.tokenData.value,
          token: result.token,
          requiresTwoFactor: false,
        });
      }
      RootStore.Get(ToastPlugin).success(t('2fa-setup-successful'));
      RootStore.Get(DialogStore).close();
      onSuccess?.();
    } catch (error) {
      RootStore.Get(ToastPlugin).error(
        error instanceof Error ? error.message : t('verification-failed')
      );
    } finally {
      setLoading(false);
    }
  };

  return (
    <div className="flex flex-col gap-3 items-center py-2">
      <Icon icon="hugeicons:authorized" width="30" height="30" />
      <div className="text-xl font-bold text-center">{t('scan-this-qr-code-with-your-authenticator-app')}</div>
      <div className="flex justify-center items-center bg-white rounded-xl p-2 w-fit mt-1">
        <QRCodeSVG value={qrCodeUrl} size={200} />
      </div>
      <div className="text-desc text-xs text-center break-all">{t('or-enter-this-code-manually')} {totpSecret}</div>
      <Input
        type="password"
        variant="bordered"
        size="sm"
        className="max-w-xs"
        label={t('password')}
        placeholder={t('enter-your-password')}
        value={currentPassword}
        onValueChange={setCurrentPassword}
      />
      <InputOtp
        className="mt-1"
        length={6}
        radius="lg"
        size="lg"
        value={totpToken}
        onValueChange={setTotpToken}
        onComplete={(value) => {
          setTotpToken(value);
          if (currentPassword) {
            void verify(value);
          }
        }}
      />
      <Button
        className="mt-2"
        color="primary"
        isLoading={loading}
        isDisabled={totpToken.trim().length !== 6}
        onPress={() => void verify()}
      >
        {t('verify')}
      </Button>
    </div>
  );
}

interface DisableTwoFactorModalProps {
  onSuccess?: () => void;
}

export function Disable2FAModal({ onSuccess }: DisableTwoFactorModalProps) {
  const { t } = useTranslation();
  const [totpToken, setTotpToken] = useState("");
  const [currentPassword, setCurrentPassword] = useState("");
  const [loading, setLoading] = useState(false);

  const submit = async () => {
    const code = totpToken.trim();
    if (code.length !== 6 || loading) return;
    setLoading(true);
    try {
      const result = await nativeClient().disableTwoFactor({
        code,
        current_password: currentPassword || null,
      });
      const userStore = RootStore.Get(UserStore);
      if (userStore.tokenData.value) {
        userStore.tokenData.save({
          ...userStore.tokenData.value,
          token: result.token,
          requiresTwoFactor: false,
        });
      }
      RootStore.Get(ToastPlugin).success(t('your-changes-have-been-saved'));
      RootStore.Get(DialogStore).close();
      onSuccess?.();
    } catch (error) {
      RootStore.Get(ToastPlugin).error(
        error instanceof Error ? error.message : t('verification-failed')
      );
    } finally {
      setLoading(false);
    }
  };

  return (
    <div className="flex flex-col gap-3 items-center py-4">
      <Icon icon="hugeicons:authorized" width="30" height="30" />
      <div className="text-lg font-bold text-center">{t('two-factor-authentication')}</div>
      <Input
        type="password"
        variant="bordered"
        size="sm"
        className="max-w-xs"
        label={t('password')}
        placeholder={t('enter-your-password')}
        value={currentPassword}
        onValueChange={setCurrentPassword}
      />
      <InputOtp
        length={6}
        radius="lg"
        size="lg"
        value={totpToken}
        onValueChange={setTotpToken}
      />
      <Button
        color="danger"
        isLoading={loading}
        isDisabled={totpToken.trim().length !== 6}
        onPress={() => void submit()}
      >
        {t('confirm')}
      </Button>
    </div>
  );
}

export const ShowGen2FATokenModal = (props: TwoFactorModalProps) => {
  RootStore.Get(DialogStore).setData({
    isOpen: true,
    size: 'lg',
    content: <Gen2FATokenModal {...props} />
  });
};

export const ShowDisable2FAModal = (props: DisableTwoFactorModalProps) => {
  RootStore.Get(DialogStore).setData({
    isOpen: true,
    size: 'md',
    content: <Disable2FAModal {...props} />
  });
};

