import { useState, useEffect } from 'react';
import { useTranslation } from 'react-i18next';
import {
  Dropdown,
  DropdownTrigger,
  DropdownMenu,
  DropdownItem
} from "@heroui/dropdown";
import { Button, Spinner } from '@heroui/react';
import { Icon } from '@/components/Common/Iconify/icons';
import { listNativeFonts, fontUnavailableReason } from '../../../../upstream-api/reports';
import { FontManager, FontMetadata } from '@/lib/fontManager';

interface FontSwitcherProps {
  fontname?: string;
  onChange?: (fontname: string) => void | Promise<void>;
}

const FontSwitcher = ({ fontname = 'default', onChange }: FontSwitcherProps) => {
  const { t } = useTranslation();
  const [fonts, setFonts] = useState<FontMetadata[]>([]);
  const [loading, setLoading] = useState(true);
  const [loadingFont, setLoadingFont] = useState<string | null>(null);
  const [error, setError] = useState('');
  const [retry, setRetry] = useState(0);

  // Fetch font metadata from database on mount (no binary data - fast!)
  useEffect(() => {
    let active = true;
    const fetchFonts = async () => {
      setLoading(true);
      setError('');
      try {
        // This only fetches metadata, not binary data
        const fontList = await listNativeFonts();
        if (!active) return;
        setFonts(fontList);
        // Initialize the FontManager with metadata only
        FontManager.initializeRegistry(fontList);
      } catch (error) {
        if (active) setError(error instanceof Error ? error.message : '字体列表加载失败');
      } finally {
        if (active) setLoading(false);
      }
    };

    void fetchFonts();
    return () => { active = false };
  }, [retry]);

  // Load the current font on mount if not default
  useEffect(() => {
    if (fontname && fontname !== 'default' && fonts.length > 0) {
      let active = true;
      const font = fonts.find(item => item.name === fontname);
      const reason = font && fontUnavailableReason(font);
      if (reason) { setError(reason); return; }
      void FontManager.applyFont(fontname).then(applied => {
        if (active && !applied) setError('字体加载失败，当前使用系统字体');
      }).catch(error => { if (active) setError(error instanceof Error ? error.message : '字体加载失败'); });
      return () => { active = false };
    }
  }, [fontname, fonts]);

  const handleFontSelect = async (selectedFont: string) => {
    if (selectedFont === fontname || loadingFont) return;
    const selected = fonts.find(font => font.name === selectedFont);
    if (!selected || fontUnavailableReason(selected)) return;
    setError('');

    setLoadingFont(selectedFont);

    try {
      // Load and apply the font
      const applied = await FontManager.applyFont(selectedFont);
      if (!applied) throw new Error('字体加载失败，请重试');
      await onChange?.(selectedFont);
    } catch (error) {
      await FontManager.applyFont(fontname);
      setError(error instanceof Error ? error.message : '字体加载失败');
    } finally {
      setLoadingFont(null);
    }
  };



  const currentFont = fonts.find(f => f.name === fontname);

  if (loading) {
    return (
      <Button variant="flat" isLoading>
        {t('loading')}
      </Button>
    );
  }

  return (
    <div>
    <Dropdown>
      <DropdownTrigger>
        <Button variant="flat">
          {currentFont?.displayName || fontname || t('font-style')}
        </Button>
      </DropdownTrigger>

      <DropdownMenu
        className="p-2 max-h-[400px] overflow-y-auto"
        aria-label="Font selection"
        disabledKeys={fonts.filter(font => fontUnavailableReason(font)).map(font => font.name)}
      >
        {fonts.map((font) => (
          <DropdownItem
            key={font.name}
            className="flex items-center justify-between cursor-pointer"
            onClick={() => handleFontSelect(font.name)}
            description={fontUnavailableReason(font)}
            endContent={
              loadingFont === font.name ? (
                <Spinner size="sm" />
              ) : fontname === font.name ? (
                <Icon icon="mingcute:check-fill" width="18" height="18" />
              ) : null
            }
          >
            <span
              style={{
                fontFamily: font.isSystem ? undefined : `"${font.name}", ${font.category}`
              }}
            >
              {font.displayName}
            </span>
          </DropdownItem>
        ))}
      </DropdownMenu>
    </Dropdown>
    {error && <div role="alert" className="text-danger text-small mt-2">{error} <Button size="sm" variant="light" onPress={() => setRetry(value => value + 1)}>{t('retry')}</Button></div>}
    </div>
  );
};

export default FontSwitcher;