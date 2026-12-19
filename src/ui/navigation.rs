use super::Page;
use crate::fonts::FontFile;
use ab_glyph::Font as _;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Language {
    English,
    Chinese,
}

pub(super) struct Words {
    pub search: &'static str,
    pub popout: &'static str,
    pub popout_tip: [&'static str; 2],
    pub language: &'static str,
    pub chinese: &'static str,
}

impl Language {
    pub fn words(self) -> Words {
        match self {
            Self::English => Words {
                search: "Search processes by name, PID, user, description",
                popout: "Popout",
                popout_tip: ["Open the popout", "Close the popout"],
                language: "Navigation language",
                chinese: "Simplified Chinese",
            },
            Self::Chinese => Words {
                search: "按名称、进程 ID、用户或描述搜索进程",
                popout: "浮窗",
                popout_tip: ["打开浮窗", "关闭浮窗"],
                language: "导航语言",
                chinese: "简体中文",
            },
        }
    }
    pub fn hint(self, requested: &str) -> &'static str {
        if self == Self::English && requested == "zh-CN" {
            "No compatible font found. Install a Simplified Chinese font and restart TMOP."
        } else {
            ""
        }
    }
    pub fn page(self, page: Page) -> (&'static str, &'static str) {
        if self == Self::English {
            return (page.rail_label(), page.title());
        }
        match page {
            Page::Summary => ("概览", "系统概览"),
            Page::Performance => ("性能", "性能"),
            Page::Processes => ("进程", "进程"),
            Page::Docker => ("Docker", "Docker"),
            Page::SystemInfo => ("系统", "系统信息"),
            Page::AppHistory => ("历史", "应用历史记录"),
            Page::StartupApps => ("启动项", "启动应用"),
            Page::Users => ("用户", "用户"),
            Page::Services => ("服务", "服务"),
            Page::PowerFreq => ("功耗", "功耗与频率"),
            Page::FlightRecorder => ("记录仪", "飞行记录仪"),
            Page::Connections => ("连接", "网络连接"),
            Page::InstalledApps => ("应用", "已安装的应用"),
            Page::Drivers if cfg!(target_os = "linux") => ("内核模块", "内核模块"),
            Page::Drivers if cfg!(target_os = "macos") => ("内核扩展", "内核扩展"),
            Page::Drivers => ("驱动", "驱动程序"),
            Page::DiskSpace => ("磁盘", "磁盘空间"),
            Page::Benchmarks => ("基准", "基准测试"),
            Page::Settings => ("设置", "设置"),
        }
    }
}

// Font files are read in full on the UI thread. On Linux the first lookup also scans
// font directories. Avoid this work for English and try likely families before enumeration.
pub(super) fn resolve(
    requested: &str,
    mut load: impl FnMut(&str) -> Option<FontFile>,
    installed: impl FnOnce() -> Vec<String>,
) -> (Language, Option<FontFile>) {
    if requested != "zh-CN" {
        return (Language::English, None);
    }
    let preferred = [
        "Microsoft YaHei",
        "微软雅黑",
        "PingFang SC",
        "Hiragino Sans GB",
        "Heiti SC",
        "Noto Sans CJK SC",
        "Noto Sans SC",
        "Source Han Sans SC",
        "WenQuanYi Zen Hei",
        "WenQuanYi Micro Hei",
        "Droid Sans Fallback",
    ];
    let mut probe = |name: &str| {
        load(name).filter(|file| {
            ab_glyph::FontRef::try_from_slice_and_index(&file.bytes, file.index).is_ok_and(|face| {
                face.units_per_em().is_some()
                    && "设置简体中文".chars().all(|ch| face.glyph_id(ch).0 != 0)
            })
        })
    };
    let found = preferred.iter().find_map(|name| probe(name)).or_else(|| {
        installed()
            .iter()
            .filter(|name| !preferred.contains(&name.as_str()))
            .find_map(|name| probe(name))
    });
    if found.is_some() {
        (Language::Chinese, found)
    } else {
        (Language::English, None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn every_page_has_both_labels() {
        for page in Page::NAV.into_iter().chain([Page::Settings]) {
            for lang in [Language::English, Language::Chinese] {
                let (label, title) = lang.page(page);
                assert!(!label.is_empty() && !title.is_empty());
            }
        }
        assert_eq!(
            Language::Chinese.page(Page::Benchmarks),
            ("基准", "基准测试")
        );
    }
    #[test]
    fn missing_or_invalid_fonts_leave_english_with_a_hint() {
        for invalid in [false, true] {
            let (lang, file) = resolve(
                "zh-CN",
                |name| {
                    invalid.then(|| FontFile {
                        family: name.into(),
                        bytes: vec![0; 8],
                        index: 0,
                    })
                },
                || vec!["Other".into()],
            );
            assert!(file.is_none());
            assert_eq!(lang.page(Page::Settings), ("Settings", "Settings"));
            assert!(!lang.hint("zh-CN").is_empty());
        }
    }
    #[test]
    fn english_skips_font_search() {
        let (lang, _) = resolve("en", |_| panic!(), || panic!());
        assert!(lang.hint("en").is_empty());
    }
}
