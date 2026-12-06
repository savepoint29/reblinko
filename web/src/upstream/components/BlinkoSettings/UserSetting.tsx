import { observer } from "mobx-react-lite";
import { useTranslation } from "react-i18next";
import { Item } from "./Item";
import { RootStore } from "@/store";
import { BlinkoStore } from "@/store/blinkoStore";
import { PromiseCall, PromiseState } from "@/store/standard/PromiseState";
import { api } from "@/lib/trpc";
import { Button, Chip, Input, Table, TableBody, TableCell, TableColumn, TableHeader, TableRow } from "@heroui/react";
import { useEffect } from "react";
import { Icon } from '@/components/Common/Iconify/icons';
import { DialogStore } from "@/store/module/Dialog";
import { PasswordInput } from "../Common/PasswordInput";
import { CollapsibleCard } from "../Common/CollapsibleCard";
import { showTipsDialog } from "../Common/TipsDialog";
import { ToastPlugin } from "@/store/module/Toast/Toast";
import { DialogStandaloneStore } from "@/store/module/DialogStandalone";

const UpdateUserInfo = observer(({ id, name, password, nickname, loginType }: { id?: number, name: string, password: string, nickname?: string, loginType?: string }) => {
  const { t } = useTranslation()
  const blinko = RootStore.Get(BlinkoStore)
  const store = RootStore.Local(() => ({
    username: name,
    password,
    nickname: nickname || name,
    upsertUser: new PromiseState({
      throwOnError: true,
      function: async () => {
        const upsertItem: { name: string; password: string; nickname?: string; id?: number } = { 
          name: store.username, 
          password: store.password,
          nickname: store.nickname
        }
        if (id) upsertItem.id = id
        await PromiseCall(api.users.upsertUserByAdmin.mutate(upsertItem))
        RootStore.Get(DialogStore).close()
        blinko.userList.call()
      }
    })
  }))

  const isOauth = loginType === 'oauth'

  return <>
    <Input
      label={t('username')}
      placeholder={t('username')}
      labelPlacement="outside"
      variant="bordered"
      value={store.username}
      onChange={e => { store.username = e.target.value }}
      isDisabled={isOauth || !!id}
    />
    <Input
      label={t('nickname')}
      placeholder={t('nickname')}
      labelPlacement="outside"
      variant="bordered"
      value={store.nickname}
      onChange={e => { store.nickname = e.target.value }}
      isDisabled={!id || !!store.password}
      description={!id ? "新账号昵称初始与用户名一致，创建后可修改" : "重置密码与修改昵称分别保存"}
      className="mt-2"
    />
    <PasswordInput placeholder={t('password')} label={t('password')} value={store.password} onChange={e => { store.password = e.target.value }} />
    <div className="flex w-full mt-2">
      <Button isLoading={store.upsertUser.loading.value} className="ml-auto" color='primary' onPress={async e => {
        await store.upsertUser.call()
      }}>{t('save')}</Button>
    </div>
  </>
})

export const UserSetting = observer(() => {
  const { t } = useTranslation()
  const blinko = RootStore.Get(BlinkoStore)
  useEffect(() => {
    blinko.userList.call()
  }, [])

  return (
    <CollapsibleCard
      icon="tabler:user-cog"
      title={t('user-list')}
    >
      <Item
        leftContent={<>{t('user-list')}</>}
        rightContent={
          <Button size="sm" color="primary" startContent={<Icon icon="humbleicons:user-add" width="18" height="18" />}
            onPress={e => {
              RootStore.Get(DialogStore).setData({
                isOpen: true,
                title: t('create-user'),
                content: <UpdateUserInfo name="" password="" />
              })
            }}>{t('create-user')}</Button>
        }
      />

      <Item
        leftContent={blinko.userList.value ? <Table shadow="none" className="mb-2 max-h-[300px] overflow-y-auto">
          <TableHeader>
            <TableColumn>{t('name-db')}</TableColumn>
            <TableColumn>{t('nickname')}</TableColumn>
            <TableColumn>{t('role')}</TableColumn>
            <TableColumn>{t('login-type')}</TableColumn>
            <TableColumn>{t('action')}</TableColumn>
          </TableHeader>
          <TableBody>
            {
              blinko.userList.value!.map(i => {
                return <TableRow>
                  <TableCell>{i.name}</TableCell>
                  <TableCell>{i.nickname}</TableCell>
                  <TableCell>
                    <Chip size="sm" color="warning" variant="bordered">{i.role}</Chip>
                  </TableCell>
                  <TableCell>{t('password')}</TableCell>
                  <TableCell>
                    <div className="flex">
                      <Button isIconOnly variant="flat" size="sm" startContent={<Icon icon="tabler:edit" width="18" height="18" />} onPress={e => {
                        RootStore.Get(DialogStore).setData({
                          isOpen: true,
                          title: t('edit-user'),
                          content: <UpdateUserInfo id={Number(i.id)} name={i.name} password="" nickname={i.nickname}  />
                        })
                      }}>
                      </Button>
                      <Button isIconOnly color="danger" size="sm" className="ml-2"
                        startContent={<Icon icon="tabler:trash" width="18" height="18" />}
                        onPress={e => {
                          showTipsDialog({
                            size: 'sm',
                            title: t('confirm-to-delete'),
                            content: '仅可删除没有笔记的普通账号；管理员不可删除。请先导出并清理该账号数据。',
                            onConfirm: async () => {
                              try {
                                await RootStore.Get(ToastPlugin).promise(
                                  api.users.deleteUser.mutate({ id: Number(i.id) }),
                                  {
                                    loading: t('in-progress'),
                                    success: <b>{t('your-changes-have-been-saved')}</b>,
                                    error: (e) => {
                                      return <b>{e.message}</b>
                                    },
                                  })
                                blinko.userList.call()
                                RootStore.Get(DialogStandaloneStore).close()
                              } catch (e) {
                                // RootStore.Get(ToastPlugin).error(e.message)
                                RootStore.Get(DialogStandaloneStore).close()
                              }
                            }
                          })
                        }}>
                      </Button>
                    </div>
                  </TableCell>
                </TableRow>
              })
            }
          </TableBody>
        </Table > : null
        }
      />
    </CollapsibleCard >
  );
});