//! The native menu bar, in the learner's language. Rebuilt whenever the language changes.

use protocol::brand;
use protocol::locale::Locale;
use tauri::menu::{IsMenuItem, MenuBuilder, MenuItemBuilder, SubmenuBuilder};
use tauri::{AppHandle, Runtime};

/// Every label the menu bar shows. `{app}` stands for the product name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MenuText {
    pub about: &'static str,
    pub hide: &'static str,
    pub hide_others: &'static str,
    pub show_all: &'static str,
    pub quit: &'static str,
    pub file: &'static str,
    pub new_chat: &'static str,
    pub close_window: &'static str,
    pub edit: &'static str,
    pub undo: &'static str,
    pub redo: &'static str,
    pub cut: &'static str,
    pub copy: &'static str,
    pub paste: &'static str,
    pub select_all: &'static str,
    pub view: &'static str,
    pub search_library: &'static str,
    pub toggle_sidebar: &'static str,
    pub refresh_view: &'static str,
    pub kiosk_mode: &'static str,
}

impl MenuText {
    pub fn all(&self) -> [&'static str; 20] {
        [
            self.about, self.hide, self.hide_others, self.show_all, self.quit, self.file,
            self.new_chat, self.close_window, self.edit, self.undo, self.redo, self.cut,
            self.copy, self.paste, self.select_all, self.view, self.search_library,
            self.toggle_sidebar, self.refresh_view, self.kiosk_mode,
        ]
    }
}

macro_rules! text {
    ($about:expr, $hide:expr, $hide_others:expr, $show_all:expr, $quit:expr, $file:expr,
     $new_chat:expr, $close_window:expr, $edit:expr, $undo:expr, $redo:expr, $cut:expr,
     $copy:expr, $paste:expr, $select_all:expr, $view:expr, $search_library:expr,
     $toggle_sidebar:expr, $refresh_view:expr, $kiosk_mode:expr) => {
        MenuText {
            about: $about, hide: $hide, hide_others: $hide_others, show_all: $show_all,
            quit: $quit, file: $file, new_chat: $new_chat, close_window: $close_window,
            edit: $edit, undo: $undo, redo: $redo, cut: $cut, copy: $copy, paste: $paste,
            select_all: $select_all, view: $view, search_library: $search_library,
            toggle_sidebar: $toggle_sidebar, refresh_view: $refresh_view, kiosk_mode: $kiosk_mode,
        }
    };
}

pub fn menu_text(locale: Locale) -> MenuText {
    match locale.code {
        "es" => text!("Acerca de {app}", "Ocultar {app}", "Ocultar otros", "Mostrar todo", "Salir de {app}", "Archivo", "Nuevo chat", "Cerrar ventana", "Edición", "Deshacer", "Rehacer", "Cortar", "Copiar", "Pegar", "Seleccionar todo", "Visualización", "Buscar en la biblioteca", "Mostrar u ocultar la barra lateral", "Actualizar vista", "Modo quiosco"),
        "zh-Hans" => text!("关于 {app}", "隐藏 {app}", "隐藏其他", "全部显示", "退出 {app}", "文件", "新建对话", "关闭窗口", "编辑", "撤销", "重做", "剪切", "拷贝", "粘贴", "全选", "显示", "搜索资料库", "显示或隐藏边栏", "刷新视图", "展台模式"),
        "hi" => text!("{app} के बारे में", "{app} छिपाएँ", "अन्य छिपाएँ", "सभी दिखाएँ", "{app} बंद करें", "फ़ाइल", "नई चैट", "विंडो बंद करें", "संपादन", "पूर्ववत करें", "फिर से करें", "काटें", "कॉपी करें", "पेस्ट करें", "सभी चुनें", "दृश्य", "लाइब्रेरी में खोजें", "साइडबार दिखाएँ/छिपाएँ", "दृश्य रीफ़्रेश करें", "कियोस्क मोड"),
        "ar" => text!("حول {app}", "إخفاء {app}", "إخفاء الآخرين", "إظهار الكل", "إنهاء {app}", "ملف", "دردشة جديدة", "إغلاق النافذة", "تحرير", "تراجع", "إعادة", "قص", "نسخ", "لصق", "تحديد الكل", "عرض", "البحث في المكتبة", "إظهار الشريط الجانبي أو إخفاؤه", "تحديث العرض", "وضع الكشك"),
        "fr" => text!("À propos de {app}", "Masquer {app}", "Masquer les autres", "Tout afficher", "Quitter {app}", "Fichier", "Nouvelle discussion", "Fermer la fenêtre", "Édition", "Annuler", "Rétablir", "Couper", "Copier", "Coller", "Tout sélectionner", "Présentation", "Rechercher dans la bibliothèque", "Afficher/masquer la barre latérale", "Actualiser la vue", "Mode kiosque"),
        "pt" => text!("Sobre o {app}", "Ocultar {app}", "Ocultar outros", "Mostrar tudo", "Encerrar {app}", "Arquivo", "Novo chat", "Fechar janela", "Editar", "Desfazer", "Refazer", "Recortar", "Copiar", "Colar", "Selecionar tudo", "Visualizar", "Buscar na biblioteca", "Mostrar/ocultar barra lateral", "Atualizar visualização", "Modo quiosque"),
        "de" => text!("Über {app}", "{app} ausblenden", "Andere ausblenden", "Alle einblenden", "{app} beenden", "Ablage", "Neuer Chat", "Fenster schließen", "Bearbeiten", "Widerrufen", "Wiederholen", "Ausschneiden", "Kopieren", "Einsetzen", "Alles auswählen", "Darstellung", "Bibliothek durchsuchen", "Seitenleiste ein-/ausblenden", "Ansicht aktualisieren", "Kioskmodus"),
        "ja" => text!("{app} について", "{app} を非表示", "ほかを非表示", "すべてを表示", "{app} を終了", "ファイル", "新規チャット", "ウインドウを閉じる", "編集", "取り消す", "やり直す", "カット", "コピー", "ペースト", "すべてを選択", "表示", "ライブラリを検索", "サイドバーの表示/非表示", "表示を更新", "キオスクモード"),
        "ko" => text!("{app} 정보", "{app} 가리기", "기타 가리기", "모두 보기", "{app} 종료", "파일", "새로운 채팅", "윈도우 닫기", "편집", "실행 취소", "실행 복귀", "오려두기", "복사하기", "붙여넣기", "전체 선택", "보기", "라이브러리 검색", "사이드바 보기/가리기", "보기 새로고침", "키오스크 모드"),
        "ru" => text!("О программе {app}", "Скрыть {app}", "Скрыть остальные", "Показать все", "Завершить {app}", "Файл", "Новый чат", "Закрыть окно", "Правка", "Отменить", "Повторить", "Вырезать", "Скопировать", "Вставить", "Выбрать все", "Вид", "Поиск в библиотеке", "Показать/скрыть боковую панель", "Обновить вид", "Режим киоска"),
        "id" => text!("Tentang {app}", "Sembunyikan {app}", "Sembunyikan Lainnya", "Tampilkan Semua", "Keluar dari {app}", "File", "Obrolan Baru", "Tutup Jendela", "Edit", "Urungkan", "Ulangi", "Potong", "Salin", "Tempel", "Pilih Semua", "Tampilan", "Cari di Pustaka", "Tampilkan/Sembunyikan Bar Samping", "Segarkan Tampilan", "Mode Kios"),
        _ => text!("About {app}", "Hide {app}", "Hide Others", "Show All", "Quit {app}", "File", "New Chat", "Close Window", "Edit", "Undo", "Redo", "Cut", "Copy", "Paste", "Select All", "View", "Search Library", "Toggle Sidebar", "Refresh View", "Kiosk Mode"),
    }
}

/// Builds the menu bar in `locale` and makes it the app's. Kiosk-safe quit; no Services,
/// no Space fullscreen.
pub fn install<R: Runtime>(app: &AppHandle<R>, locale: Locale) -> tauri::Result<()> {
    let t = menu_text(locale);
    let name = |label: &str| label.replace("{app}", brand::DISPLAY);

    let quit_app = MenuItemBuilder::with_id("quit_app", name(t.quit))
        .accelerator("CmdOrCtrl+Q")
        .build(app)?;
    let app_menu = SubmenuBuilder::new(app, brand::DISPLAY)
        .about_with_text(name(t.about), None)
        .separator()
        .hide_with_text(name(t.hide))
        .hide_others_with_text(t.hide_others)
        .show_all_with_text(t.show_all)
        .separator()
        .item(&quit_app)
        .build()?;

    let new_chat = MenuItemBuilder::with_id("new_chat", t.new_chat)
        .accelerator("CmdOrCtrl+N")
        .build(app)?;
    let file_menu = SubmenuBuilder::new(app, t.file)
        .item(&new_chat)
        .separator()
        .close_window_with_text(t.close_window)
        .build()?;

    let edit_menu = SubmenuBuilder::new(app, t.edit)
        .undo_with_text(t.undo)
        .redo_with_text(t.redo)
        .separator()
        .cut_with_text(t.cut)
        .copy_with_text(t.copy)
        .paste_with_text(t.paste)
        .select_all_with_text(t.select_all)
        .build()?;

    let search_library = MenuItemBuilder::with_id("search_library", t.search_library)
        .accelerator("CmdOrCtrl+K")
        .build(app)?;
    let toggle_sidebar = MenuItemBuilder::with_id("toggle_sidebar", t.toggle_sidebar)
        .accelerator("CmdOrCtrl+\\")
        .build(app)?;
    let refresh_view = MenuItemBuilder::with_id("refresh_view", t.refresh_view)
        .accelerator("CmdOrCtrl+R")
        .build(app)?;
    let kiosk_toggle = MenuItemBuilder::with_id("kiosk_toggle", t.kiosk_mode)
        .accelerator("CmdOrCtrl+Shift+L")
        .build(app)?;
    let view_menu = SubmenuBuilder::new(app, t.view)
        .item(&search_library)
        .item(&toggle_sidebar)
        .item(&refresh_view)
        .separator()
        .item(&kiosk_toggle)
        .build()?;

    // Everything in View belongs to the studio.
    let mut menus: Vec<&dyn IsMenuItem<R>> = vec![&app_menu, &file_menu, &edit_menu];
    if protocol::product::has_mode("study") {
        menus.push(&view_menu);
    }
    let menu = MenuBuilder::new(app).items(&menus).build()?;
    app.set_menu(menu)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use protocol::locale::LOCALES;

    #[test]
    fn every_locale_labels_the_whole_menu_in_its_own_words() {
        let english = menu_text(LOCALES[0]);
        for locale in LOCALES {
            let text = menu_text(locale);
            for label in text.all() {
                assert!(!label.trim().is_empty(), "{}: empty label", locale.code);
            }
            for label in [text.about, text.hide, text.quit] {
                assert!(label.contains("{app}"), "{}: {label} must name the app", locale.code);
            }
            if locale.code != "en" {
                assert_ne!(text.new_chat, english.new_chat, "{} is untranslated", locale.code);
            }
        }
    }
}
