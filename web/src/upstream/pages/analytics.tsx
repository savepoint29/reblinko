import React, { useEffect } from 'react'
import { observer } from "mobx-react-lite"
import { loadDailyNoteCount, loadMonthlyStats, type UpstreamMonthlyStats } from "../../upstream-api/reports"
import { useTranslation } from "react-i18next"
import { HeatMap } from "@/components/BlinkoAnalytics/HeatMap"
import { StatsCards } from "@/components/BlinkoAnalytics/StatsCards"
import { TagDistributionChart } from "@/components/BlinkoAnalytics/TagDistributionChart"
import dayjs from "dayjs"
import { Dropdown, DropdownTrigger, DropdownMenu, DropdownItem, Button } from "@heroui/react"
import { Icon } from '@/components/Common/Iconify/icons'
import { ScrollArea } from '@/components/Common/ScrollArea'

const Analytics = observer(() => {
  const { t } = useTranslation()
  const [selectedMonth, setSelectedMonth] = React.useState(dayjs().format("YYYY-MM"))
  const [daily, setDaily] = React.useState<{ date: string; count: number }[]>([])
  const [stats, setStats] = React.useState<UpstreamMonthlyStats | null>(null)
  const [loading, setLoading] = React.useState(true)
  const [error, setError] = React.useState('')
  const [retry, setRetry] = React.useState(0)
  useEffect(() => {
    let active = true
    setLoading(true)
    setError('')
    setStats(null)
    Promise.all([loadDailyNoteCount(), loadMonthlyStats({ month: selectedMonth })])
      .then(([counts, monthly]) => { if (active) { setDaily(counts); setStats(monthly) } })
      .catch(reason => { if (active) setError(reason instanceof Error ? reason.message : '统计加载失败') })
      .finally(() => { if (active) setLoading(false) })
    return () => { active = false }
  }, [selectedMonth, retry])

  const last12Months = Array.from({ length: 12 }, (_, i) => {
    return dayjs().subtract(i, "month").format("YYYY-MM")
  })

  const data = daily.map(item => [
    item.date,
    item.count
  ] as [string, number]) ?? []


  return (
    <ScrollArea onBottom={() => { }} fixMobileTopBar className="px-6 space-y-2 md:p-6 md:space-y-6  mx-auto max-w-7xl" >
      <div className="w-72">
        <Dropdown>
          <DropdownTrigger>
            <Button
              variant="flat"
              className="w-[160px] justify-between bg-default-100 hover:bg-default-200"
              size="md"
              endContent={<Icon icon="mdi:chevron-down" className="h-4 w-4" />}
              startContent={<Icon icon="mdi:calendar" className="h-4 w-4" />}
            >
              {selectedMonth}
            </Button>
          </DropdownTrigger>
          <DropdownMenu
            aria-label="Select month"
            selectionMode="single"
            selectedKeys={[selectedMonth]}
            className="max-h-[400px]"
            onSelectionChange={(key) => {
              const value = Array.from(key)[0] as string
              setSelectedMonth(value)
            }}
          >
            {last12Months.map((month) => (
              <DropdownItem
                key={month}
                className="data-[selected=true]:bg-primary-500/20"
              >
                {month}
              </DropdownItem>
            ))}
          </DropdownMenu>
        </Dropdown>
      </div>

      {loading && <div role="status">{t('loading')}</div>}
      {error && <div role="alert" className="flex items-center gap-3"><span>{error}</span><Button onPress={() => setRetry(value => value + 1)}>{t('retry')}</Button></div>}
      {stats && <StatsCards stats={stats} />}
      {!loading && !error && stats?.noteCount === 0 && <div role="status">该月没有笔记</div>}

      {!loading && !error && <HeatMap
        data={data}
        title={t('heatMapTitle')}
        description={t('heatMapDescription')}
      />}

      {
        stats?.tagStats && stats.tagStats.length > 0 && (
          <TagDistributionChart tagStats={stats.tagStats} />
        )
      }
    </ScrollArea >
  )
})

export default Analytics