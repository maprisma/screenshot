//! Tray menu model and tooltip formatting for Maprisma Screenshot.
use maprisma_screenshot::i18n::{choices, tr, trf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Activate,
    CaptureRegion,
    CaptureRegionOcr,
    CaptureFull,
    CaptureWindow,
    CopyLastOcr,
    SetLanguage(String),
    Quit,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub id: i32,
    pub label: String,
    pub enabled: bool,
    pub separator: bool,
    pub action: Option<Action>,
    pub children: Vec<Item>,
}

impl Item {
    pub fn find(&self, id: i32) -> Option<&Self> {
        if self.id == id {
            Some(self)
        } else {
            self.children.iter().find_map(|c| c.find(id))
        }
    }

    pub fn activate(&self, id: i32) -> Option<Action> {
        self.find(id)
            .filter(|i| i.enabled && !i.separator)
            .and_then(|i| i.action.clone())
    }
}

pub fn tooltip(count: usize, has_ocr: bool) -> String {
    let base = if count == 0 {
        tr("tray_tooltip_empty")
    } else {
        let n = count.to_string();
        trf("tray_tooltip_count", &[("n", n.as_str())])
    };
    if has_ocr {
        format!("{base} · OCR")
    } else {
        base
    }
}

pub fn menu(has_last_ocr: bool) -> Item {
    let item = |id, label: String, enabled, action| Item {
        id,
        label,
        enabled,
        separator: false,
        action,
        children: vec![],
    };
    let sep = |id| Item {
        id,
        label: String::new(),
        enabled: true,
        separator: true,
        action: None,
        children: vec![],
    };

    let mut languages = item(18, tr("settings_language"), true, None);
    languages.children = choices()
        .into_iter()
        .enumerate()
        .map(|(i, (code, label))| {
            item(
                100 + i as i32,
                label,
                true,
                Some(Action::SetLanguage(code)),
            )
        })
        .collect();

    Item {
        id: 0,
        label: String::new(),
        enabled: true,
        separator: false,
        action: None,
        children: vec![
            item(
                10,
                tr("capture_region_ocr"),
                true,
                Some(Action::CaptureRegionOcr),
            ),
            item(11, tr("capture_region"), true, Some(Action::CaptureRegion)),
            item(12, tr("capture_full"), true, Some(Action::CaptureFull)),
            item(13, tr("capture_window"), true, Some(Action::CaptureWindow)),
            sep(14),
            item(
                15,
                tr("tray_copy_last_ocr"),
                has_last_ocr,
                Some(Action::CopyLastOcr),
            ),
            item(16, tr("tray_open"), true, Some(Action::Activate)),
            sep(17),
            languages,
            item(20, tr("tray_quit"), true, Some(Action::Quit)),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menu_structure_and_actions() {
        let m = menu(true);
        assert_eq!(m.id, 0);
        assert_eq!(m.activate(10), Some(Action::CaptureRegionOcr));
        assert_eq!(m.activate(11), Some(Action::CaptureRegion));
        assert_eq!(m.activate(12), Some(Action::CaptureFull));
        assert_eq!(m.activate(13), Some(Action::CaptureWindow));
        assert!(m.find(14).unwrap().separator);
        assert_eq!(m.activate(14), None);
        assert!(m.find(15).unwrap().enabled);
        assert_eq!(m.activate(15), Some(Action::CopyLastOcr));
        assert_eq!(m.activate(16), Some(Action::Activate));
        assert!(m.find(17).unwrap().separator);
        assert_eq!(m.activate(17), None);
        assert_eq!(m.activate(20), Some(Action::Quit));

        let lang_menu = m.find(18).expect("language submenu");
        let lang_choices = choices();
        assert_eq!(lang_menu.children.len(), lang_choices.len());
        for (i, (code, _)) in lang_choices.into_iter().enumerate() {
            assert_eq!(m.activate(100 + i as i32), Some(Action::SetLanguage(code)));
        }
    }

    #[test]
    fn activate_respects_disabled_ocr_and_unknown_ids() {
        let m = menu(false);
        assert!(!m.find(15).unwrap().enabled);
        assert_eq!(m.activate(15), None);
        assert_eq!(m.activate(18), None);
        assert_eq!(m.activate(999), None);
    }

    #[test]
    fn tooltip_formats_counts_and_ocr_state() {
        let empty = tooltip(0, false);
        assert!(!empty.is_empty());
        assert!(!empty.contains("OCR"));

        let one = tooltip(1, false);
        assert!(one.contains('1'));
        assert!(!one.contains("OCR"));

        let one_ocr = tooltip(1, true);
        assert!(one_ocr.contains('1'));
        assert!(one_ocr.contains("OCR"));

        let many_ocr = tooltip(7, true);
        assert!(many_ocr.contains('7'));
        assert!(many_ocr.contains("OCR"));
    }
}
