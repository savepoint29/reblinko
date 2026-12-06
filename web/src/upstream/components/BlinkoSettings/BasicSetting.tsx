import { observer } from "mobx-react-lite";
import { Alert, Button, Chip, Input, Switch, Tooltip, Image } from "@heroui/react";
import { RootStore } from "@/store";
import { Icon } from '@/components/Common/Iconify/icons';
import { UserStore } from "@/store/user";
import { useTranslation } from "react-i18next";
import { DialogStore } from "@/store/module/Dialog";
import { UpdateUserInfo, UpdateUserPassword } from "../Common/UpdateUserInfo";
import { Item } from "./Item";
import { Copy } from "../Common/Copy";
import { MarkdownRender } from "../Common/MarkdownRender";
import { PromiseCall, PromiseState } from "@/store/standard/PromiseState";
import { api } from "@/lib/trpc";
import { BlinkoStore } from "@/store/blinkoStore";
import { useEffect, useRef, useState } from "react";
import { motion, AnimatePresence } from "motion/react";
import { nativeClient } from "../../../upstream-api";
import { useResourceUrl } from "../../../upstream-api/resource-hooks";
import { CollapsibleCard } from "../Common/CollapsibleCard";
import { eventBus } from "@/lib/event";
import { ToastPlugin } from "@/store/module/Toast/Toast";
import { ShowDisable2FAModal, ShowGen2FATokenModal } from "../Common/TwoFactorModal/gen2FATokenModal";

import { showTipsDialog } from "../Common/TipsDialog";
import { DialogStandaloneStore } from "@/store/module/DialogStandalone";
import { UploadFileWrapper } from "../Common/UploadFile";
import Avatar from "boring-avatars";
import { signOut } from "../Auth/auth-client";
import { getBlinkoEndpoint } from "@/lib/blinkoEndpoint";

export const BasicSetting = observer(() => {
  const user = RootStore.Get(UserStore)
  const avatar = useResourceUrl(user.userInfo.value?.image ?? "")
  const { t } = useTranslation()
  const blinko = RootStore.Get(BlinkoStore)

  const store = RootStore.Local(() => ({
    webhookEndpoint: '',
    privateToken: '',
    totpToken: '',
    showToken: false,
    showQRCode: false,
    totpSecret: '',
    qrCodeUrl: '',
    showLowPermToken: false,
    lowPermToken: '',
    setShowToken(value: boolean) {
      this.showToken = value;
    },
    setShowQRCode(value: boolean) {
      this.showQRCode = value;
    },
    setTotpSecret(value: string) {
      this.totpSecret = value;
    },
    setQrCodeUrl(value: string) {
      this.qrCodeUrl = value;
    },
    setShowLowPermToken(value: boolean) {
      this.showLowPermToken = value;
    },
    setLowPermToken(value: string) {
      this.lowPermToken = value;
    },
    setRigster: new PromiseState({
      function: async (value: boolean) => {
        return await PromiseCall(api.config.update.mutate({
          key: 'isAllowRegister',
          value
        }))
      }
    }),
    genLowPermToken: new PromiseState({
      function: async () => {
        const response = await PromiseCall(api.users.genLowPermToken.mutate());
        return response;
      }
    }),
  }))

  const CODE = `curl -X 'POST' '${getBlinkoEndpoint() ?? window.location.origin}/api/v2/notes' \\\n      -H 'Content-Type: application/json' \\\n      -H 'Authorization: Bearer ${store.privateToken}' \\\n      -d '{ "content": "🎉Hello,Blinko! --send from api ", "note_type":0 }'\n`
  const CODE_SNIPPET = `\`\`\`javascript\n //blinko api document:${getBlinkoEndpoint() ?? window.location.origin}/api-doc\n ${CODE} \`\`\``

  useEffect(() => {
    if (user.role === 'superadmin') void nativeClient().getWebhookStatus().then(c=>{store.webhookEndpoint=c.endpoint??''}).catch(()=>{})
  }, [blinko.config.value])

  return (
    <CollapsibleCard
      icon="tabler:settings"
      title={t('basic-information')}
    >
      <Item
        leftContent={<>{t('name')}</>}
        rightContent={
          <div className="flex gap-2 items-center">
            <div className="text-desc">{user.name}</div>
            <div className="relative group">
              <UploadFileWrapper
                acceptImage
                onUpload={async ({ filePath }) => {
                  if (!user.userInfo.value?.id) return
                  await PromiseCall(api.users.upsertUser.mutate({
                    id: Number(user.userInfo.value?.id),
                    image: filePath
                  }));
                  await user.userInfo.call(Number(user.id))

                }}
              >
                {user.userInfo.value?.image ? (
                  <img
                    src={avatar.url}
                    alt="avatar"
                    className="w-10 h-10 rounded-full object-cover cursor-pointer hover:opacity-80 transition-opacity"
                  />
                ) : (
                  <Image src="/logo.png" width={30} />
                )}
              </UploadFileWrapper>
            </div>

            <Button aria-label={t('change-user-info')} variant="flat" isIconOnly startContent={<Icon icon="tabler:edit" width="20" height="20" />} size='sm'
              onPress={e => {
                RootStore.Get(DialogStore).setData({
                  isOpen: true,
                  title: t('change-user-info'),
                  content: <UpdateUserInfo />
                })
              }} />
            <Button aria-label={t('rest-user-password')} variant="flat" isIconOnly startContent={<Icon icon="material-symbols:password" width="20" height="20" />} size='sm'
              onPress={e => {
                RootStore.Get(DialogStore).setData({
                  title: t('rest-user-password'),
                  isOpen: true,
                  content: <UpdateUserPassword />
                })
              }} />
          </div>
        }
      />

      <Item
        leftContent={
          <div className="flex flex-col gap-1">
            <div className="flex items-center gap-2">
              <div>{t('access-token')}</div>
              <Button
                isIconOnly
                variant="flat"
                size="sm"
                onPress={async () => {
                  if (!store.showToken) store.privateToken = (await nativeClient().getPrivateAccountToken()).token;
                  store.setShowToken(!store.showToken)
                }}
              >
                <Icon
                  icon={store.showToken ? "mdi:eye-off" : "mdi:eye"}
                  width="20"
                  height="20"
                />
              </Button>
            </div>
            <Tooltip content={<div className="text-sm text-desc max-w-[300px]">仅用于 MCP 的笔记读取与保存，不适用于普通 HTTP API。</div>}>
              <div
                className="text-xs text-yellow-500 cursor-pointer"
                onClick={async () => {
                  const response = await store.genLowPermToken.call();
                  if (response?.token) {
                    RootStore.Get(DialogStore).setData({
                      isOpen: true,
                      title: t('generate-low-permission-token'),
                      content: (
                        <div className="flex flex-col gap-4">
                          <Alert
                            color="warning"
                            description="仅用于 MCP 的笔记读取与保存，不适用于普通 HTTP API。"
                            title={t('this-token-is-only-displayed-once-please-save-it-properly')}
                            variant="faded"
                          />
                          <Input
                            readOnly
                            className="w-full"
                            value={response.token}
                            endContent={<Copy size={20} content={response.token} />}
                          />
                        </div>
                      )
                    });
                  }
                }}
              >
                {t('generate-low-permission-token')}
              </div>
            </Tooltip>
          </div>
        }
        rightContent={
          <div className="flex gap-2 items-center">
            <Input
              disabled
              className="w-[150px] md:w-[300px]"
              value={store.showToken ? store.privateToken : '••••••••••••••••'}
              type={store.showToken ? "text" : "password"}
              endContent={<Copy size={20} content={store.showToken ? store.privateToken : ''} />}
            />

            <Icon
              className="cursor-pointer hover:rotate-180 !transition-all"
              onClick={async () => {
                store.privateToken = (await nativeClient().rotateAccountToken()).token
                store.setShowToken(true)
              }}
              icon="fluent:arrow-sync-12-filled"
              width="20"
              height="20"
            />
          </div>
        }
      />

      {
        <AnimatePresence>
          {store.showToken && (
            <motion.div
              initial={{ height: 0, opacity: 0, scale: 0.95 }}
              animate={{
                height: "auto",
                opacity: 1,
                scale: 1,
              }}
              exit={{
                height: 0,
                opacity: 0,
                scale: 0.95
              }}
              transition={{
                duration: 0.3,
                ease: [0.23, 1, 0.32, 1],
                scale: {
                  type: "spring",
                  damping: 15,
                  stiffness: 300
                }
              }}
            >
              <Item
                leftContent={
                  <div className="w-full flex-1 relative">
                    <Copy size={20} content={CODE} className="absolute top-4 right-2" />
                    <MarkdownRender content={CODE_SNIPPET} />
                  </div>
                }
              />
            </motion.div>
          )}
        </AnimatePresence>
      }

      {
        user.role == 'superadmin' &&
        <Item
          leftContent={<>{t('allow-register')}</>}
          rightContent={<Switch
            thumbIcon={store.setRigster.loading.value ? <Icon icon="eos-icons:three-dots-loading" width="24" height="24" /> : null}
            isDisabled={store.setRigster.loading.value}
            isSelected={user.canRegister.value}
            onChange={async e => {
              await store.setRigster.call(e.target.checked)
              user.canRegister.call()
            }}
          />} />
      }

      {
        user.role == 'superadmin' &&
        <Item
          leftContent={<>Webhook</>}
          rightContent={<>
            <Input
              placeholder="Enter webhook URL"
              value={store.webhookEndpoint}
              onChange={(e) => store.webhookEndpoint = e.target.value}
              onBlur={async () => {
                await nativeClient().updateWebhookConfig({endpoint:store.webhookEndpoint||null, enabled:!!store.webhookEndpoint})
              }}
              className="w-[150px] md:w-[300px]"
            />
          </>} />
      }

      <Item
        leftContent={<>{t('hide-pc-editor')}</>}
        rightContent={
          <div className="flex gap-2 items-center">
            <Switch
              isSelected={blinko.config.value?.hidePcEditor ?? false}
              onChange={async (e) => {
                await PromiseCall(api.config.update.mutate({
                  key: 'hidePcEditor',
                  value: e.target.checked
                }));
                blinko.config.call();
              }}
            />
          </div>
        }
      />

      <Item
        leftContent={<>{t('two-factor-authentication')}</>}
        rightContent={<TwoFactorSettingControl />}
      />

      <Item
        leftContent={<></>}
        rightContent={
          <Tooltip placement="bottom" content={t('logout')}>
            <Button isIconOnly startContent={<Icon icon="hugeicons:logout-05" width="20" height="20" />} color='danger' onPress={async () => {
              await signOut({ callbackUrl: '/signin' })
              eventBus.emit('user:signout')
            }}></Button>
          </Tooltip>
        } />
    </CollapsibleCard>
  );
});

type TwoFactorLoadState = 'loading' | 'error' | 'enabled' | 'disabled';

const TwoFactorSettingControl = () => {
  const { t } = useTranslation();
  const [statusState, setStatusState] = useState<TwoFactorLoadState>('loading');
  const [submitting, setSubmitting] = useState(false);
  const mountedRef = useRef(true);

  const refresh = async () => {
    setStatusState('loading');
    try {
      const status = await nativeClient().getTwoFactorStatus();
      if (mountedRef.current) {
        setStatusState(status.enabled ? 'enabled' : 'disabled');
      }
    } catch {
      if (mountedRef.current) {
        setStatusState('error');
      }
    }
  };

  useEffect(() => {
    mountedRef.current = true;
    void refresh();
    return () => {
      mountedRef.current = false;
    };
  }, []);

  const startSetup = async () => {
    setSubmitting(true);
    try {
      const setup = await nativeClient().setupTwoFactor();
      ShowGen2FATokenModal({
        totpSecret: setup.secret,
        qrCodeUrl: setup.otpauth_url,
        onSuccess: () => void refresh(),
      });
    } catch (error) {
      RootStore.Get(ToastPlugin).error(
        error instanceof Error ? error.message : t('operation-failed')
      );
    } finally {
      setSubmitting(false);
    }
  };

  if (statusState === 'loading') {
    return (
      <div className="flex items-center gap-2">
        <Chip size="sm" color="default" variant="flat">
          {t('loading', { defaultValue: 'Loading...' })}
        </Chip>
      </div>
    );
  }

  if (statusState === 'error') {
    return (
      <div className="flex items-center gap-2">
        <Chip size="sm" color="warning" variant="flat">
          {t('operation-failed', { defaultValue: 'Failed to load status' })}
        </Chip>
        <Button size="sm" variant="flat" onPress={() => void refresh()}>
          {t('retry', { defaultValue: 'Retry' })}
        </Button>
      </div>
    );
  }

  const enabled = statusState === 'enabled';
  return (
    <div className="flex items-center gap-2">
      <Chip size="sm" color={enabled ? "success" : "default"} variant="flat">
        {enabled ? "Enabled" : "Disabled"}
      </Chip>
      {enabled ? (
        <Button
          size="sm"
          color="danger"
          variant="flat"
          onPress={() =>
            ShowDisable2FAModal({
              onSuccess: () => void refresh(),
            })
          }
        >
          {t('disable')}
        </Button>
      ) : (
        <Button
          size="sm"
          color="primary"
          isLoading={submitting}
          onPress={() => void startSetup()}
        >
          {t('enable')}
        </Button>
      )}
    </div>
  );
};
