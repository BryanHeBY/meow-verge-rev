import getSystem from '@/utils/get-system'
const OS = getSystem()

// Meow Light: blue action, warm amber accent, white surface.
// Darker amber keeps secondary text legible against the light surfaces.
export const defaultTheme = {
  primary_color: '#006BB8',
  secondary_color: '#965500',
  primary_text: '#102A43',
  secondary_text: '#526B7A',
  info_color: '#006BB8',
  error_color: '#BD2630',
  warning_color: '#A84407',
  success_color: '#14743B',
  background_color: '#EAF8FF',
  paper_color: '#FFFFFF',
  font_family: `-apple-system, BlinkMacSystemFont,"Microsoft YaHei UI", "Microsoft YaHei", Roboto, "Helvetica Neue", Arial, sans-serif, "Apple Color Emoji"${
    OS === 'windows' ? ', twemoji mozilla' : ''
  }`,
}

// Meow Dark: accessible sky blue and gold on a cool slate surface.
export const defaultDarkTheme = {
  ...defaultTheme,
  primary_color: '#2CB5FF',
  secondary_color: '#FFB340',
  primary_text: '#E8F2FA',
  background_color: '#0B1720',
  paper_color: '#152430',
  secondary_text: '#9DB6C6',
  info_color: '#2CB5FF',
  error_color: '#FF6B70',
  warning_color: '#FFC774',
  success_color: '#33C377',
}
