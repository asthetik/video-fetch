export interface NamingPreset {
  label: string;
  template: string;
}

// The first preset mirrors AppSettings::default().filename_template so a
// fresh install opens with 标题 selected; existing settings are never reset.
export const NAMING_PRESETS: NamingPreset[] = [
  { label: "标题", template: "%(title)s.%(ext)s" },
  { label: "标题 + ID", template: "%(title)s [%(id)s].%(ext)s" },
  { label: "UP主 / 标题", template: "%(uploader)s/%(title)s [%(id)s].%(ext)s" },
  {
    label: "日期_标题",
    template: "%(timestamp>%Y-%m-%dT%H-%M-%S)s_%(title)s.%(ext)s",
  },
  {
    label: "日期_标题+ID",
    template: "%(timestamp>%Y-%m-%dT%H-%M-%S)s_%(title)s [%(id)s].%(ext)s",
  },
];

export function findNamingPreset(template: string): NamingPreset | undefined {
  return NAMING_PRESETS.find((preset) => preset.template === template);
}
