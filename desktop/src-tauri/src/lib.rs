//! Окно десктопа: открывает сайт ВКонтакте Store и больше ничего не делает.
//! Своего сервера и токенов VK здесь нет. Вход — обычный переход VK ID
//! в этом же окне, cookie сессии лежит в профиле окна и переживает запуск.
//! Обновления приходят с GitHub Releases и проверяются подписью открытым ключом.

use std::net::{TcpStream, ToSocketAddrs};
use std::sync::Mutex;
use std::time::Duration;

use tauri::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem, Submenu};
use tauri::webview::{NewWindowResponse, WebviewWindowBuilder};
use tauri::{AppHandle, Manager, WebviewUrl, WebviewWindow};
use tauri_plugin_deep_link::DeepLinkExt;
use tauri_plugin_window_state::{StateFlags, WindowExt};
use url::Url;

/// Адрес по умолчанию — прод. Dev-вариант собирается с
/// `VKS_SITE_URL=https://dev.vkontakte.store`.
pub const DEFAULT_SITE_URL: &str = "https://vkontakte.store";

const WINDOW_TITLE: &str = "ВКонтакте Store";
const WINDOW_LABEL: &str = "main";

/// Только macOS. Системная полоса заголовка прозрачная и лежит поверх страницы,
/// поэтому сайт должен знать, что он открыт в окне на macOS. Сайт удалённый,
/// своего моста у страницы нет: признаки — классы `desktop-macOS` и
/// `desktop-macOS-compact` на `<html>`. Ставятся только на страницах своего
/// сайта, не на входе VK ID и не на оплате. В полноэкранном режиме кнопки окна
/// скрыты, тогда добавляется `desktop-macOS-fullscreen`, и сайт убирает отступ
/// под них.
#[cfg(target_os = "macos")]
const MACOS_DESKTOP_SCRIPT: &str = r#"
(function () {
  var CLASS = 'desktop-macOS';
  var COMPACT = 'desktop-macOS-compact';
  var FULL = 'desktop-macOS-fullscreen';
  var HOSTS = ['vkontakte.store', 'www.vkontakte.store', 'dev.vkontakte.store', 'app.vkontakte.store'];
  function ours() {
    var h = location.hostname;
    if (HOSTS.indexOf(h) !== -1) return location.protocol === 'https:';
    return (h === 'localhost' || h === '127.0.0.1') && location.protocol === 'http:';
  }
  function mark() {
    var root = document.documentElement;
    if (!root || !ours()) return;
    if (!root.classList.contains(CLASS)) root.classList.add(CLASS);
    if (!root.classList.contains(COMPACT)) root.classList.add(COMPACT);
  }
  window.__vksMacFullscreen = function (on) {
    var root = document.documentElement;
    if (!root || !ours()) return;
    mark();
    root.classList.toggle(FULL, !!on);
  };
  // Верхние полосы, за пустые места которых можно двигать окно.
  // Кнопки, ссылки и вкладки внутри них Tauri сам оставляет кликабельными.
  var BARS = '.vks-user-menu, .vks-header, .site-header, #landing header, .vks-boot';
  function bars() {
    if (!ours()) return;
    var list = document.querySelectorAll(BARS);
    for (var i = 0; i < list.length; i++) {
      if (list[i].getAttribute('data-tauri-drag-region') !== 'deep') {
        list[i].setAttribute('data-tauri-drag-region', 'deep');
      }
    }
  }
  function refresh() {
    mark();
    bars();
  }
  refresh();
  document.addEventListener('DOMContentLoaded', refresh);
  // Если страница сама перепишет class у <html>, классы возвращаются.
  try {
    new MutationObserver(refresh).observe(document, { childList: true, subtree: true, attributes: true, attributeFilter: ['class'] });
  } catch (e) {}
})();
"#;

/// Схема ссылок, которые открывают приложение: `vkstore://open/app/...`.
const DEEP_LINK_SCHEME: &str = "vkstore";

/// Хосты, на которые VK ID реально умеет вернуть код. Другой https-адрес
/// в сборку не пускаем: человек ввёл бы пароль VK на чужой странице.
const ALLOWED_HTTPS_HOSTS: &[&str] = &[
    "vkontakte.store",
    "dev.vkontakte.store",
    "app.vkontakte.store",
];

/// Адрес сайта этой сборки, нужен пунктам меню и глубоким ссылкам.
struct SiteUrl(Url);

/// Глубокая ссылка, пришедшая до того, как окно создано.
struct PendingDeepLink(Mutex<Option<Url>>);

pub fn run() -> Result<(), String> {
    let site = configured_site_url()?;
    let site_for_window = site.clone();

    let mut builder = tauri::Builder::default()
        .plugin(
            // Первый плагин: второй запуск не плодит окно, фокус возвращаем в него.
            // С включённой возможностью deep-link аргументы второго запуска
            // (ссылка vkstore://) уходят в плагин глубоких ссылок.
            tauri_plugin_single_instance::init(|app, _args, _cwd| {
                focus_main(app);
            }),
        )
        .plugin(tauri_plugin_deep_link::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(
            tauri_plugin_window_state::Builder::new()
                .with_state_flags(window_state_flags())
                .build(),
        )
        .manage(SiteUrl(site.clone()))
        .manage(PendingDeepLink(Mutex::new(None)));

    if updater_configured() {
        builder = builder.plugin(tauri_plugin_updater::Builder::new().build());
    }

    builder
        .menu(|app| build_menu(app))
        .on_menu_event(|app, event| on_menu(app, &event))
        .on_window_event(|window, event| {
            // Вход и выход из полноэкранного режима меняют размер окна.
            #[cfg(target_os = "macos")]
            if matches!(event, tauri::WindowEvent::Resized(_)) {
                if let Some(webview) = window.app_handle().get_webview_window(window.label()) {
                    sync_macos_fullscreen(&webview);
                }
            }
            #[cfg(not(target_os = "macos"))]
            let _ = (window, event);
        })
        .setup(move |app| {
            let handle = app.handle().clone();

            // AppImage и portable-сборки система сама не регистрирует.
            #[cfg(any(target_os = "linux", windows))]
            if let Err(err) = app.deep_link().register_all() {
                eprintln!("deep link register failed: {err}");
            }

            let deep_handle = handle.clone();
            app.deep_link().on_open_url(move |event| {
                for url in event.urls() {
                    handle_deep_link(&deep_handle, &url);
                }
            });
            // Запуск по ссылке: на macOS событие могло прийти раньше подписки,
            // на Windows и Linux ссылка лежит в аргументах командной строки.
            let startup_links = app.deep_link().get_current().ok().flatten().or_else(|| {
                std::env::args()
                    .nth(1)
                    .and_then(|arg| Url::parse(&arg).ok())
                    .filter(|url| url.scheme() == DEEP_LINK_SCHEME)
                    .map(|url| vec![url])
            });
            if let Some(url) = startup_links.and_then(|urls| urls.into_iter().next()) {
                if let Some(target) = deep_link_target(&url, &site_for_window) {
                    *app.state::<PendingDeepLink>().0.lock().unwrap() = Some(target);
                }
            }

            let initial = app
                .state::<PendingDeepLink>()
                .0
                .lock()
                .unwrap()
                .take()
                .unwrap_or_else(|| site_for_window.clone());

            let site_for_nav = site_for_window.clone();
            let site_for_load = site_for_window.clone();
            let builder =
                WebviewWindowBuilder::new(app, WINDOW_LABEL, WebviewUrl::External(initial))
                .title(WINDOW_TITLE)
                .inner_size(1100.0, 720.0)
                .min_inner_size(800.0, 480.0)
                .center()
                .focused(true)
                // Пока сайт грузится, фон как у шапки кабинета, а не белая вспышка.
                .background_color(tauri::window::Color(0x51, 0x81, 0xb8, 255))
                // Профиль на диске. incognito стёр бы cookie сессии при выходе.
                .incognito(false)
                // На Linux и Windows буфер обмена из коробки выключен, вставка в таблице молчала бы.
                .enable_clipboard_access()
                .on_document_title_changed(|window, _title| {
                    let _ = window.set_title(WINDOW_TITLE);
                })
                .on_navigation(move |url| {
                    // На macOS wry 0.57 отдаёт сюда и навигацию фреймов, только URL.
                    match navigation_decision(url, &site_for_nav) {
                        NavigationDecision::Allow => true,
                        NavigationDecision::Block => false,
                        NavigationDecision::OpenExternal => {
                            // Чужой адрес не оставляем под заголовком «ВКонтакте Store».
                            open_external(url);
                            false
                        }
                    }
                })
                .on_new_window(|url, _features| {
                    // window.open (помощь, группа VK) уходит в системный браузер.
                    // Служебный фрейм Метрики снаружи не открываем.
                    if new_window_decision(&url) == NewWindowDecision::OpenExternal {
                        open_external(&url);
                    }
                    NewWindowResponse::Deny
                })
                .on_page_load(move |window, payload| {
                    if payload.event() != tauri::webview::PageLoadEvent::Finished {
                        return;
                    }
                    #[cfg(target_os = "macos")]
                    sync_macos_fullscreen(&window);
                    if is_offline_page(payload.url()) {
                        // Страница «нет связи» собрана внутрь приложения и не знает,
                        // прод это или dev: адрес подставляем отсюда.
                        let site_js = serde_json::to_string(site_for_load.as_str())
                            .unwrap_or_else(|_| "\"https://vkontakte.store/\"".to_string());
                        let _ = window.eval(format!(
                            "window.__vksSetSite && window.__vksSetSite({site_js})"
                        ));
                    }
                })
                // Голосовой ввод в ИИ-чате: запрос микрофона от сайта разрешаем сами.
                // На macOS wry и так разрешает, на Windows WebView2 спросил бы своё окно,
                // а WebKitGTK без обработчика молча отказывает.
                .on_permission_request(|_webview, kind| match kind {
                    tauri::webview::PermissionKind::Microphone => {
                        tauri::webview::PermissionResponse::Allow
                    }
                    _ => tauri::webview::PermissionResponse::Default,
                });

            // В WKWebView на macOS navigator.mediaDevices по умолчанию выключен,
            // и сайт считает, что браузер не умеет записывать голос.
            #[cfg(target_os = "macos")]
            let builder = match macos_media_capture_configuration() {
                Some(configuration) => builder.with_webview_configuration(configuration),
                None => builder,
            };

            // Только macOS: страница сайта получает классы desktop-macOS
            // и desktop-macOS-compact на <html>.
            #[cfg(target_os = "macos")]
            let builder = builder
                .title_bar_style(tauri::TitleBarStyle::Overlay)
                .hidden_title(true)
                // Центр красной кнопки — 16 pt от левого края: x задаёт левый край кнопки.
                // y — кандидат, вертикаль на живом окне ещё не сверена.
                .traffic_light_position(macos_traffic_light_position())
                .initialization_script(MACOS_DESKTOP_SCRIPT);

            let window = builder.build()?;

            #[cfg(target_os = "linux")]
            enable_linux_media_stream(&window);

            // Размер и положение с прошлого запуска. Если сохранённого нет, остаётся центр.
            let _ = window.restore_state(window_state_flags());
            #[cfg(target_os = "macos")]
            sync_macos_fullscreen(&window);

            // Сайт недоступен (нет сети, сервер лежит) — показываем свою страницу,
            // а не пустое окно или системную ошибку WebView.
            let probe_window = window.clone();
            let probe_site = site_for_window.clone();
            std::thread::spawn(move || {
                if !site_reachable(&probe_site) {
                    show_offline(&probe_window);
                }
            });

            if updater_configured() {
                let app = handle.clone();
                tauri::async_runtime::spawn(async move {
                    if let Err(err) = install_update_if_any(&app, false).await {
                        eprintln!("updater check failed: {err}");
                    }
                });
            }
            Ok(())
        })
        .run(tauri::generate_context!())
        .map_err(|err| err.to_string())
}

/// Левый край красной кнопки: при ширине кнопки около 14 pt центр оказывается
/// в 16 pt от левого края окна.
#[cfg(any(test, target_os = "macos"))]
const MACOS_TRAFFIC_LIGHT_X: f64 = 9.0;
/// Стартовый кандидат: связь y с вертикалью кнопок в tao не совпадает с x.
#[cfg(any(test, target_os = "macos"))]
const MACOS_TRAFFIC_LIGHT_Y: f64 = 18.0;
/// Верхняя граница разумного отступа: выше окно уже не похоже на обычное.
#[cfg(any(test, target_os = "macos"))]
const MACOS_TRAFFIC_LIGHT_Y_MAX: f64 = 80.0;

/// Позиция кнопок окна macOS. В обычной сборке y всегда значение по умолчанию.
#[cfg(target_os = "macos")]
fn macos_traffic_light_position() -> tauri::LogicalPosition<f64> {
    tauri::LogicalPosition::new(MACOS_TRAFFIC_LIGHT_X, traffic_light_y())
}

/// y для `traffic_light_position`. Переменная `VKS_TRAFFIC_LIGHT_Y` читается
/// только если сборка шла с `VKS_TEST_BUILD=1`.
#[cfg(target_os = "macos")]
fn traffic_light_y() -> f64 {
    traffic_light_y_or_default(traffic_light_y_override().as_deref())
}

/// Значение из окружения только у тестовой сборки. В обычной сборке — `None`,
/// переменная не читается.
#[cfg(target_os = "macos")]
fn traffic_light_y_override() -> Option<String> {
    #[cfg(vks_test_build)]
    {
        std::env::var("VKS_TRAFFIC_LIGHT_Y").ok()
    }
    #[cfg(not(vks_test_build))]
    {
        None
    }
}

/// Некорректное значение отбрасывается: остаётся [`MACOS_TRAFFIC_LIGHT_Y`].
#[cfg(any(test, target_os = "macos"))]
fn traffic_light_y_or_default(raw: Option<&str>) -> f64 {
    raw.and_then(parse_traffic_light_y)
        .unwrap_or(MACOS_TRAFFIC_LIGHT_Y)
}

/// Разбор `VKS_TRAFFIC_LIGHT_Y`: конечное число от 0 до [`MACOS_TRAFFIC_LIGHT_Y_MAX`].
/// Пустая строка, мусор, бесконечность и выход за диапазон — `None`, тогда берётся значение по умолчанию.
#[cfg(any(test, target_os = "macos"))]
fn parse_traffic_light_y(raw: &str) -> Option<f64> {
    let value: f64 = raw.trim().parse().ok()?;
    if value.is_finite() && (0.0..=MACOS_TRAFFIC_LIGHT_Y_MAX).contains(&value) {
        Some(value)
    } else {
        None
    }
}

/// Сообщить странице, полноэкранное ли окно: в этом режиме macOS прячет кнопки окна.
#[cfg(target_os = "macos")]
fn sync_macos_fullscreen(window: &WebviewWindow) {
    let full = window.is_fullscreen().unwrap_or(false);
    let _ = window.eval(format!(
        "window.__vksMacFullscreen && window.__vksMacFullscreen({full})"
    ));
}

fn window_state_flags() -> StateFlags {
    StateFlags::SIZE | StateFlags::POSITION | StateFlags::MAXIMIZED | StateFlags::FULLSCREEN
}

fn focus_main<R: tauri::Runtime>(app: &AppHandle<R>) {
    if let Some(window) = app.get_webview_window(WINDOW_LABEL) {
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
    }
}

fn build_menu<R: tauri::Runtime>(app: &tauri::AppHandle<R>) -> tauri::Result<Menu<R>> {
    // На macOS вставка в поле работает только если в меню есть штатные пункты правки.
    #[cfg(target_os = "macos")]
    let app_menu = Submenu::with_items(
        app,
        WINDOW_TITLE,
        true,
        &[
            &PredefinedMenuItem::about(app, Some("О программе «ВКонтакте Store»"), None)?,
            &PredefinedMenuItem::separator(app)?,
            &PredefinedMenuItem::hide(app, Some("Скрыть"))?,
            &PredefinedMenuItem::hide_others(app, Some("Скрыть остальные"))?,
            &PredefinedMenuItem::show_all(app, Some("Показать все"))?,
            &PredefinedMenuItem::separator(app)?,
            &PredefinedMenuItem::quit(app, Some("Выйти"))?,
        ],
    )?;
    let file = Submenu::with_items(
        app,
        "Файл",
        true,
        &[
            &MenuItem::with_id(app, "open-browser", "Открыть в браузере", true, None::<&str>)?,
            &PredefinedMenuItem::separator(app)?,
            &PredefinedMenuItem::close_window(app, Some("Закрыть окно"))?,
            &PredefinedMenuItem::quit(app, Some("Выход"))?,
        ],
    )?;
    let edit = Submenu::with_items(
        app,
        "Правка",
        true,
        &[
            &PredefinedMenuItem::undo(app, Some("Отменить"))?,
            &PredefinedMenuItem::redo(app, Some("Повторить"))?,
            &PredefinedMenuItem::separator(app)?,
            &PredefinedMenuItem::cut(app, Some("Вырезать"))?,
            &PredefinedMenuItem::copy(app, Some("Копировать"))?,
            &PredefinedMenuItem::paste(app, Some("Вставить"))?,
            &PredefinedMenuItem::select_all(app, Some("Выделить всё"))?,
        ],
    )?;
    let mut view_items: Vec<Box<dyn tauri::menu::IsMenuItem<R>>> = vec![
        Box::new(MenuItem::with_id(
            app,
            "reload",
            "Обновить",
            true,
            Some("CmdOrCtrl+R"),
        )?),
        Box::new(MenuItem::with_id(
            app,
            "home",
            "На главную",
            true,
            Some("CmdOrCtrl+Shift+H"),
        )?),
        Box::new(PredefinedMenuItem::separator(app)?),
        Box::new(PredefinedMenuItem::fullscreen(app, Some("Во весь экран"))?),
    ];
    if updater_configured() {
        view_items.push(Box::new(PredefinedMenuItem::separator(app)?));
        view_items.push(Box::new(MenuItem::with_id(
            app,
            "check-update",
            "Проверить обновления…",
            true,
            None::<&str>,
        )?));
    }
    let view_refs: Vec<&dyn tauri::menu::IsMenuItem<R>> =
        view_items.iter().map(|item| item.as_ref()).collect();
    let view = Submenu::with_items(app, "Вид", true, &view_refs)?;
    let window_menu = Submenu::with_items(
        app,
        "Окно",
        true,
        &[
            &PredefinedMenuItem::minimize(app, Some("Свернуть"))?,
            &PredefinedMenuItem::maximize(app, Some("Развернуть"))?,
        ],
    )?;

    #[cfg(target_os = "macos")]
    let menu = Menu::with_items(app, &[&app_menu, &file, &edit, &view, &window_menu])?;
    #[cfg(not(target_os = "macos"))]
    let menu = Menu::with_items(app, &[&file, &edit, &view, &window_menu])?;
    Ok(menu)
}

fn on_menu(app: &AppHandle, event: &MenuEvent) {
    let site = app.state::<SiteUrl>().0.clone();
    let window = app.get_webview_window(WINDOW_LABEL);
    match event.id().0.as_str() {
        "reload" => {
            if let Some(window) = window {
                let on_offline = window.url().map(|url| is_offline_page(&url)).unwrap_or(false);
                if on_offline {
                    go_home_if_reachable(window, site);
                } else {
                    let _ = window.eval("location.reload()");
                }
            }
        }
        "home" => {
            if let Some(window) = window {
                go_home_if_reachable(window, site);
            }
        }
        "open-browser" => {
            // Текущая страница сайта, если открыта она; иначе корень сайта.
            let current = window
                .as_ref()
                .and_then(|w| w.url().ok())
                .filter(|url| {
                    url.scheme() == "https"
                        && host_eq(
                            url.host_str().unwrap_or(""),
                            site.host_str().unwrap_or(""),
                        )
                })
                .unwrap_or(site);
            let _ = open::that(current.as_str());
        }
        "check-update" => {
            let app = app.clone();
            tauri::async_runtime::spawn(async move {
                if let Err(err) = install_update_if_any(&app, true).await {
                    eprintln!("updater check failed: {err}");
                    message(
                        &app,
                        "Не удалось проверить обновления. Проверьте подключение к интернету и попробуйте позже.",
                    );
                }
            });
        }
        _ => {}
    }
}

fn go_home_if_reachable(window: WebviewWindow, site: Url) {
    std::thread::spawn(move || {
        if site_reachable(&site) {
            let _ = window.navigate(site);
        } else {
            show_offline(&window);
        }
    });
}

fn message(app: &AppHandle, text: &str) {
    use tauri_plugin_dialog::{DialogExt, MessageDialogKind};
    app.dialog()
        .message(text)
        .title(WINDOW_TITLE)
        .kind(MessageDialogKind::Info)
        .show(|_| {});
}

/// Страница «нет связи» лежит внутри приложения: `tauri://localhost` на macOS и Linux,
/// `http://tauri.localhost` на Windows.
fn is_offline_page(url: &Url) -> bool {
    let host = url.host_str().unwrap_or("");
    (url.scheme() == "tauri" && host == "localhost")
        || (matches!(url.scheme(), "http" | "https") && host == "tauri.localhost")
}

/// Показать встроенную страницу «нет связи».
fn show_offline(window: &WebviewWindow) {
    #[cfg(windows)]
    const OFFLINE: &str = "http://tauri.localhost/offline.html";
    #[cfg(not(windows))]
    const OFFLINE: &str = "tauri://localhost/offline.html";
    if let Ok(url) = Url::parse(OFFLINE) {
        let _ = window.navigate(url);
    }
}

/// Есть ли TCP-соединение с сайтом. Ответа HTTP не ждём: нужен только признак,
/// что сеть есть и сервер принимает соединения.
fn site_reachable(site: &Url) -> bool {
    let Some(host) = site.host_str() else {
        return false;
    };
    let port = site.port_or_known_default().unwrap_or(443);
    let Ok(addrs) = (host, port).to_socket_addrs() else {
        return false;
    };
    addrs
        .into_iter()
        .any(|addr| TcpStream::connect_timeout(&addr, Duration::from_secs(6)).is_ok())
}

/// Адрес, зашитый при сборке (`VKS_SITE_URL` или прод).
pub fn configured_site_url() -> Result<Url, String> {
    parse_site_url(env!("VKS_SITE_URL")).map_err(|err| format!("Не открываю окно: {err}"))
}

/// Пускаем только известные адреса сайта и локальную разработку.
/// Путь, параметры и логин в адресе запрещены: сборка открывает корень сайта.
pub fn parse_site_url(raw: &str) -> Result<Url, &'static str> {
    let url = Url::parse(raw.trim()).map_err(|_| "адрес сайта не разбирается")?;
    if !url.username().is_empty() || url.password().is_some() {
        return Err("в адресе сайта не должно быть логина и пароля");
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err("адрес сайта задаётся без параметров и якоря");
    }
    if url.path() != "/" && !url.path().is_empty() {
        return Err("адрес сайта — это только хост, без пути");
    }
    let host = url.host_str().ok_or("в адресе сайта нет хоста")?;
    match url.scheme() {
        "https" => {
            if !ALLOWED_HTTPS_HOSTS.contains(&host) {
                return Err(
                    "для https разрешены только vkontakte.store, dev.vkontakte.store и app.vkontakte.store",
                );
            }
            if url.port().is_some() {
                return Err("у адреса сайта порт не указывается");
            }
        }
        "http" => {
            if host != "localhost" && host != "127.0.0.1" {
                return Err("по http можно открыть только localhost");
            }
        }
        _ => return Err("нужен http для localhost или https для сайта"),
    }
    Ok(url)
}

/// Куда браузер реально уходит при входе. Стартуем на id.vk.ru/authorize,
/// VK может перекинуть на id.vk.com или login.vk.com. vk.com целиком не входит:
/// ссылка на группу должна открыться снаружи, а не подменить кабинет.
const VK_ID_HOSTS: &[&str] = &["id.vk.ru", "id.vk.com", "login.vk.com", "login.vk.ru"];

/// confirmation_url редиректа ЮKassa — страница на yoomoney.ru.
/// yookassa.ru — тот же платёж, если касса откроет свой поддомен.
/// Чужой банк 3-D Secure сюда не входит: это уже не касса.
const PAYMENT_HOSTS: &[&str] = &["yoomoney.ru", "yookassa.ru"];

/// Что сделать с адресом из `on_navigation`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NavigationDecision {
    /// Оставить в окне.
    Allow,
    /// Запретить молча: служебный фрейм Яндекс.Метрики.
    Block,
    /// Запретить и открыть во внешнем браузере.
    OpenExternal,
}

/// Что сделать с адресом из `on_new_window`. Само окно приложения не создаётся.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NewWindowDecision {
    /// Запретить молча: служебный фрейм Яндекс.Метрики.
    Deny,
    /// Запретить новое окно и открыть адрес во внешнем браузере.
    OpenExternal,
}

/// Решение обработчика `window.open`. Служебные фреймы Метрики не открываем
/// снаружи: иначе на macOS при каждом запуске открывается
/// `https://mc.yandex.ru/metrika/match.html`.
fn new_window_decision(url: &Url) -> NewWindowDecision {
    if is_yandex_metrika_frame(url) {
        NewWindowDecision::Deny
    } else {
        NewWindowDecision::OpenExternal
    }
}

/// Решение обработчика навигации окна. Служебные фреймы Метрики не пускаем
/// в окно и не открываем снаружи: иначе на macOS при каждом запуске
/// открывается `https://mc.yandex.ru/metrika/match.html`.
fn navigation_decision(url: &Url, site: &Url) -> NavigationDecision {
    if is_offline_page(url) || navigation_allowed(url, site) {
        NavigationDecision::Allow
    } else if is_yandex_metrika_frame(url) {
        NavigationDecision::Block
    } else {
        NavigationDecision::OpenExternal
    }
}

/// Служебный фрейм счётчика: схема http(s), хост `mc.yandex.*`, путь `/metrika/…`.
/// Проверяем разобранный URL, без поиска подстроки во всей строке адреса.
fn is_yandex_metrika_frame(url: &Url) -> bool {
    if !matches!(url.scheme(), "http" | "https") {
        return false;
    }
    let Some(host) = url.host_str() else {
        return false;
    };
    is_mc_yandex_host(host) && url.path().starts_with("/metrika/")
}

/// `mc.yandex.ru`, `mc.yandex.com`, `mc.yandex.md`, `mc.yandex.com.tr` и такие же.
/// `mc.yandex.ru.evil.test` и `mc.yandex.evil.com` не считаются хостом Метрики.
fn is_mc_yandex_host(host: &str) -> bool {
    let host = host.to_ascii_lowercase();
    let mut labels = host.split('.');
    if labels.next() != Some("mc") || labels.next() != Some("yandex") {
        return false;
    }
    match (labels.next(), labels.next(), labels.next()) {
        (Some(tld), None, None) => is_dns_label(tld),
        (Some("com"), Some(region), None) => is_dns_label(region),
        _ => false,
    }
}

fn is_dns_label(label: &str) -> bool {
    let bytes = label.as_bytes();
    !bytes.is_empty()
        && bytes[0] != b'-'
        && bytes[bytes.len() - 1] != b'-'
        && bytes
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || *byte == b'-')
}

/// В окне остаются хост сборки (и его вариант с www), вход VK ID и страница оплаты.
/// http — только localhost и 127.0.0.1, и только если сама сборка локальная.
pub fn navigation_allowed(url: &Url, site: &Url) -> bool {
    let Some(host) = url.host_str() else {
        return false;
    };
    if url.port().is_some() && url.scheme() != "http" {
        return false;
    }
    match url.scheme() {
        "https" => {
            let site_host = site.host_str().unwrap_or("");
            host_eq(host, site_host)
                || (site.scheme() == "https" && host_eq(host, &format!("www.{site_host}")))
                || host_in(host, VK_ID_HOSTS)
                || host_in(host, PAYMENT_HOSTS)
        }
        "http" => local_host(host) && local_host(site.host_str().unwrap_or("")),
        _ => false,
    }
}

/// `vkstore://open/<путь>?<параметры>` → страница сайта `<сайт>/<путь>?<параметры>`.
/// Ссылка может только открыть страницу своего сайта: выход из пути (`..`)
/// отбрасывается, остаётся корень сайта.
pub fn deep_link_target(link: &Url, site: &Url) -> Option<Url> {
    if link.scheme() != DEEP_LINK_SCHEME {
        return None;
    }
    if !link.username().is_empty() || link.password().is_some() || link.port().is_some() {
        return Some(site.clone());
    }
    let host = link.host_str().unwrap_or("");
    let path = link.path().trim_start_matches('/');
    let joined = if !host.is_empty() && host != "open" {
        if path.is_empty() {
            host.to_string()
        } else {
            format!("{host}/{path}")
        }
    } else {
        path.to_string()
    };
    let bad = joined
        .split('/')
        .any(|part| part == ".." || part == "." || part.contains('%'));
    let mut target = site.clone();
    if bad {
        return Some(site.clone());
    }
    target.set_path(&format!("/{joined}"));
    target.set_query(link.query());
    target.set_fragment(link.fragment());
    if !navigation_allowed(&target, site) {
        return Some(site.clone());
    }
    Some(target)
}

fn handle_deep_link(app: &AppHandle, link: &Url) {
    let site = app.state::<SiteUrl>().0.clone();
    let Some(target) = deep_link_target(link, &site) else {
        return;
    };
    if let Some(window) = app.get_webview_window(WINDOW_LABEL) {
        let _ = window.navigate(target);
        focus_main(app);
    } else {
        *app.state::<PendingDeepLink>().0.lock().unwrap() = Some(target);
    }
}

fn open_external(url: &Url) {
    if matches!(url.scheme(), "http" | "https" | "mailto" | "tel") {
        let _ = open::that(url.as_str());
    }
}

fn local_host(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost") || host == "127.0.0.1"
}

fn host_eq(host: &str, expected: &str) -> bool {
    host.eq_ignore_ascii_case(expected)
}

/// Точное имя или поддомен. «notyoomoney.ru» и «yoomoney.ru.evil.test» не проходят.
fn host_in(host: &str, parents: &[&str]) -> bool {
    let host = host.to_ascii_lowercase();
    parents.iter().any(|parent| {
        let parent = parent.to_ascii_lowercase();
        host == parent || host.ends_with(&format!(".{parent}"))
    })
}

/// Пустой ключ в конфиге — это выключенные обновления, а не ошибка сборки.
/// Закрытый ключ подписи в репозиторий не кладётся.
fn updater_configured() -> bool {
    let Ok(conf) = serde_json::from_str::<serde_json::Value>(include_str!("../tauri.conf.json"))
    else {
        return false;
    };
    let Some(updater) = conf.pointer("/plugins/updater") else {
        return false;
    };
    let pubkey = updater
        .get("pubkey")
        .and_then(|value| value.as_str())
        .unwrap_or("")
        .trim();
    if pubkey.is_empty() {
        return false;
    }
    updater
        .get("endpoints")
        .and_then(|value| value.as_array())
        .is_some_and(|items| {
            items
                .iter()
                .any(|item| item.as_str().is_some_and(|url| !url.is_empty()))
        })
}

/// Качаем обновление и ставим его на диск. Окно само не перезапускаем:
/// в таблице могут быть несохранённые правки, новая версия подхватится со следующего запуска.
/// `manual` — проверка из меню: тогда говорим и о том, что обновлений нет.
async fn install_update_if_any(app: &AppHandle, manual: bool) -> Result<(), String> {
    use tauri_plugin_updater::UpdaterExt;
    let updater = app.updater().map_err(|err| err.to_string())?;
    let Some(update) = updater.check().await.map_err(|err| err.to_string())? else {
        if manual {
            message(app, "У вас последняя версия.");
        }
        return Ok(());
    };
    let version = update.version.clone();
    update
        .download_and_install(|_chunk, _total| {}, || {})
        .await
        .map_err(|err| err.to_string())?;
    message(
        app,
        &format!(
            "Версия {version} скачана и установлена. Она включится при следующем запуске приложения."
        ),
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{
        navigation_allowed, navigation_decision, new_window_decision, parse_site_url,
        parse_traffic_light_y, traffic_light_y_or_default, NavigationDecision, NewWindowDecision,
        DEFAULT_SITE_URL, MACOS_TRAFFIC_LIGHT_X, MACOS_TRAFFIC_LIGHT_Y,
    };
    use url::Url;

    fn parsed(raw: &str) -> Url {
        Url::parse(raw).unwrap_or_else(|_| panic!("адрес {raw}"))
    }

    #[test]
    fn site_url_allowlist() {
        let prod = parse_site_url(DEFAULT_SITE_URL).expect("prod");
        assert_eq!(prod.scheme(), "https");
        assert_eq!(prod.host_str(), Some("vkontakte.store"));

        assert!(parse_site_url("https://dev.vkontakte.store").is_ok());

        assert!(parse_site_url("https://app.vkontakte.store").is_ok());
        assert!(parse_site_url("https://vkontakte.store/").is_ok());
        assert!(parse_site_url("http://localhost:3000").is_ok());
        assert!(parse_site_url("http://127.0.0.1:3000/").is_ok());

        assert!(parse_site_url("http://dev.vkontakte.store").is_err());
        assert!(parse_site_url("https://localhost:3000").is_err());
        assert!(parse_site_url("https://evil.example").is_err());
        assert!(parse_site_url("https://dev.vkontakte.store/login").is_err());
        assert!(parse_site_url("https://dev.vkontakte.store/?next=1").is_err());
        assert!(parse_site_url("https://user:pass@dev.vkontakte.store").is_err());
        assert!(parse_site_url("file:///etc/passwd").is_err());
        assert!(parse_site_url("javascript:alert(1)").is_err());
    }

    #[test]
    fn window_keeps_only_site_login_and_payment() {
        let dev = parsed("https://vkontakte.store/");
        let local = parsed("http://localhost:3000");

        assert!(navigation_allowed(
            &parsed("https://vkontakte.store/app/billing?payment=pay-1"),
            &dev
        ));
        assert!(navigation_allowed(
            &parsed("https://id.vk.ru/authorize?response_type=code"),
            &dev
        ));
        assert!(navigation_allowed(&parsed("https://id.vk.com/auth"), &dev));
        assert!(navigation_allowed(&parsed("https://login.vk.com/"), &dev));
        assert!(navigation_allowed(
            &parsed("https://yoomoney.ru/checkout/payments/v2/contract?orderId=1"),
            &dev
        ));
        assert!(navigation_allowed(
            &parsed("https://checkout.yoomoney.ru/pay"),
            &dev
        ));
        assert!(navigation_allowed(
            &parsed("https://yookassa.ru/checkout"),
            &dev
        ));

        assert!(!navigation_allowed(
            &parsed("https://vk.com/vkstorevk"),
            &dev
        ));
        assert!(!navigation_allowed(
            &parsed("https://evil.example/phish"),
            &dev
        ));
        assert!(!navigation_allowed(
            &parsed("https://app.vkontakte.store/"),
            &dev
        ));
        assert!(!navigation_allowed(
            &parsed("https://vkontakte.store.evil.test/"),
            &dev
        ));
        assert!(!navigation_allowed(
            &parsed("https://notyoomoney.ru/checkout"),
            &dev
        ));
        assert!(!navigation_allowed(
            &parsed("https://yoomoney.ru.evil.test/"),
            &dev
        ));
        assert!(!navigation_allowed(
            &parsed("http://vkontakte.store/"),
            &dev
        ));
        assert!(!navigation_allowed(&parsed("http://localhost:3000/"), &dev));
        assert!(!navigation_allowed(&parsed("http://evil.example/"), &dev));
        assert!(!navigation_allowed(
            &parsed("https://vkontakte.store:8443/"),
            &dev
        ));
        assert!(!navigation_allowed(&parsed("file:///tmp/x"), &dev));
        assert!(!navigation_allowed(&parsed("javascript:alert(1)"), &dev));
        assert!(!navigation_allowed(&parsed("about:blank"), &dev));

        assert!(navigation_allowed(
            &parsed("http://localhost:3000/app/groups"),
            &local
        ));
        assert!(navigation_allowed(
            &parsed("http://127.0.0.1:3000/login"),
            &local
        ));
        assert!(navigation_allowed(
            &parsed("https://id.vk.ru/authorize"),
            &local
        ));
        assert!(!navigation_allowed(
            &parsed("https://vkontakte.store/"),
            &local
        ));
        assert!(!navigation_allowed(&parsed("http://192.168.0.1/"), &local));
    }

    #[test]
    fn metrika_frames_are_blocked_without_opening_browser() {
        let site = parsed("https://vkontakte.store/");

        for raw in [
            "https://mc.yandex.ru/metrika/match.html",
            "https://mc.yandex.com/metrika/match.html",
            "https://mc.yandex.md/metrika/match.html",
            "https://mc.yandex.com.tr/metrika/watch.js",
            "http://mc.yandex.ru/metrika/match.html",
            "https://MC.YANDEX.RU/metrika/match.html",
        ] {
            let url = parsed(raw);
            assert!(
                !navigation_allowed(&url, &site),
                "{raw} не должен оставаться в окне"
            );
            assert_eq!(
                navigation_decision(&url, &site),
                NavigationDecision::Block,
                "{raw}"
            );
        }

        // Помощь, группа VK и прочие внешние ссылки по-прежнему уходят в браузер.
        assert_eq!(
            navigation_decision(&parsed("https://vk.com/vkstorevk"), &site),
            NavigationDecision::OpenExternal
        );
        assert_eq!(
            navigation_decision(&parsed("https://yandex.ru/support/metrica/"), &site),
            NavigationDecision::OpenExternal
        );
        assert_eq!(
            navigation_decision(&parsed("https://mc.yandex.ru/"), &site),
            NavigationDecision::OpenExternal
        );
        assert_eq!(
            navigation_decision(&parsed("https://metrika.yandex.ru/"), &site),
            NavigationDecision::OpenExternal
        );

        // Вход VK ID и свой сайт остаются в окне.
        assert_eq!(
            navigation_decision(
                &parsed("https://id.vk.ru/authorize?response_type=code"),
                &site
            ),
            NavigationDecision::Allow
        );
        assert_eq!(
            navigation_decision(&parsed("https://vkontakte.store/app"), &site),
            NavigationDecision::Allow
        );

        // Подстрока в чужом адресе не делает его фреймом Метрики.
        assert_eq!(
            navigation_decision(
                &parsed("https://evil.example/?next=https://mc.yandex.ru/metrika/match.html"),
                &site
            ),
            NavigationDecision::OpenExternal
        );
        assert_eq!(
            navigation_decision(
                &parsed("https://mc.yandex.ru.evil.test/metrika/match.html"),
                &site
            ),
            NavigationDecision::OpenExternal
        );
        assert_eq!(
            navigation_decision(
                &parsed("https://mc.yandex.evil.com/metrika/match.html"),
                &site
            ),
            NavigationDecision::OpenExternal
        );
        assert_eq!(
            navigation_decision(&parsed("https://notmc.yandex.ru/metrika/match.html"), &site),
            NavigationDecision::OpenExternal
        );
    }

    #[test]
    fn new_window_denies_metrika_without_opening_browser() {
        for raw in [
            "https://mc.yandex.ru/metrika/match.html",
            "https://mc.yandex.com/metrika/match.html",
            "https://mc.yandex.md/metrika/match.html",
            "https://mc.yandex.com.tr/metrika/watch.js",
            "http://mc.yandex.ru/metrika/match.html",
            "https://MC.YANDEX.RU/metrika/match.html",
        ] {
            assert_eq!(
                new_window_decision(&parsed(raw)),
                NewWindowDecision::Deny,
                "{raw}"
            );
        }

        // Помощь, группа VK и прочие внешние ссылки по-прежнему уходят в браузер.
        assert_eq!(
            new_window_decision(&parsed("https://vk.com/vkstorevk")),
            NewWindowDecision::OpenExternal
        );
        assert_eq!(
            new_window_decision(&parsed("https://yandex.ru/support/metrica/")),
            NewWindowDecision::OpenExternal
        );
        assert_eq!(
            new_window_decision(&parsed("https://mc.yandex.ru/")),
            NewWindowDecision::OpenExternal
        );
        assert_eq!(
            new_window_decision(&parsed("https://metrika.yandex.ru/")),
            NewWindowDecision::OpenExternal
        );

        // Вход VK ID и оплата, если их открыли через window.open, тоже снаружи.
        assert_eq!(
            new_window_decision(&parsed("https://id.vk.ru/authorize?response_type=code")),
            NewWindowDecision::OpenExternal
        );
        assert_eq!(
            new_window_decision(&parsed("https://yoomoney.ru/checkout/payments/v2/contract")),
            NewWindowDecision::OpenExternal
        );
        assert_eq!(
            new_window_decision(&parsed("https://yookassa.ru/checkout")),
            NewWindowDecision::OpenExternal
        );

        // Подстрока в чужом адресе не делает его фреймом Метрики.
        assert_eq!(
            new_window_decision(&parsed(
                "https://evil.example/?next=https://mc.yandex.ru/metrika/match.html"
            )),
            NewWindowDecision::OpenExternal
        );
        assert_eq!(
            new_window_decision(&parsed("https://mc.yandex.ru.evil.test/metrika/match.html")),
            NewWindowDecision::OpenExternal
        );
        assert_eq!(
            new_window_decision(&parsed("https://mc.yandex.evil.com/metrika/match.html")),
            NewWindowDecision::OpenExternal
        );
        assert_eq!(
            new_window_decision(&parsed("https://notmc.yandex.ru/metrika/match.html")),
            NewWindowDecision::OpenExternal
        );
    }

    #[test]
    fn traffic_light_y_parses_finite_values_in_range() {
        assert_eq!(MACOS_TRAFFIC_LIGHT_X, 9.0);
        assert_eq!(MACOS_TRAFFIC_LIGHT_Y, 18.0);

        for raw in ["18", "16", "12", "6", "0", " 18.0 ", "0.0"] {
            let expected: f64 = raw.trim().parse().unwrap();
            assert_eq!(parse_traffic_light_y(raw), Some(expected), "{raw}");
            assert_eq!(traffic_light_y_or_default(Some(raw)), expected, "{raw}");
        }

        for raw in [
            "",
            "   ",
            "abc",
            "18px",
            "18,5",
            "-1",
            "81",
            "NaN",
            "inf",
            "-inf",
            "1e999",
        ] {
            assert_eq!(parse_traffic_light_y(raw), None, "{raw}");
            assert_eq!(
                traffic_light_y_or_default(Some(raw)),
                MACOS_TRAFFIC_LIGHT_Y,
                "{raw}"
            );
        }

        assert_eq!(traffic_light_y_or_default(None), MACOS_TRAFFIC_LIGHT_Y);
    }
}

#[cfg(test)]
mod deep_link_tests {
    use super::deep_link_target;
    use url::Url;

    fn parsed(raw: &str) -> Url {
        Url::parse(raw).unwrap()
    }

    #[test]
    fn deep_links_open_pages_of_own_site_only() {
        let prod = parsed("https://vkontakte.store/");
        assert_eq!(
            deep_link_target(&parsed("vkstore://open/app/products?group=1"), &prod)
                .unwrap()
                .as_str(),
            "https://vkontakte.store/app/products?group=1"
        );
        assert_eq!(
            deep_link_target(&parsed("vkstore://app/groups"), &prod)
                .unwrap()
                .as_str(),
            "https://vkontakte.store/app/groups"
        );
        assert_eq!(
            deep_link_target(&parsed("vkstore://open"), &prod).unwrap().as_str(),
            "https://vkontakte.store/"
        );
        // Разбор URL сам схлопывает «..», и адрес всё равно остаётся на своём сайте.
        let escaped = deep_link_target(&parsed("vkstore://open/../../etc"), &prod).unwrap();
        assert_eq!(escaped.host_str(), Some("vkontakte.store"));
        let encoded = deep_link_target(&parsed("vkstore://open/%2e%2e/admin"), &prod).unwrap();
        assert_eq!(encoded.host_str(), Some("vkontakte.store"));
        assert_eq!(
            deep_link_target(&parsed("vkstore://user@evil.example/"), &prod).unwrap().host_str(),
            Some("vkontakte.store")
        );
        assert!(deep_link_target(&parsed("https://evil.example/"), &prod).is_none());
    }

    #[test]
    fn www_alias_stays_in_window() {
        let prod = parsed("https://vkontakte.store/");
        assert!(super::navigation_allowed(&parsed("https://www.vkontakte.store/"), &prod));
        assert!(!super::navigation_allowed(&parsed("https://www.vkontakte.store.evil.test/"), &prod));
        assert!(!super::navigation_allowed(&parsed("https://vk.com/vkstorevk"), &prod));
    }
}

/// WKWebView на macOS прячет `navigator.mediaDevices`, пока не включена настройка
/// `mediaDevicesEnabled`: у WebKit она по умолчанию выключена для встроенных окон.
/// Публичного API для неё нет, поэтому пишем её через KVC до создания окна:
/// после создания настройка уже не действует. Если ключа нет в этой версии macOS,
/// исключение ловим и окно открывается как раньше.
#[cfg(target_os = "macos")]
fn macos_media_capture_configuration()
-> Option<objc2::rc::Retained<objc2_web_kit::WKWebViewConfiguration>> {
    use objc2::runtime::NSObjectProtocol;
    use objc2_foundation::{NSNumber, NSString};

    let mtm = objc2::MainThreadMarker::new()?;
    let configuration = unsafe { objc2_web_kit::WKWebViewConfiguration::new(mtm) };
    let preferences = unsafe { configuration.preferences() };
    let key = NSString::from_str("mediaDevicesEnabled");
    if !preferences.respondsToSelector(objc2::sel!(setMediaDevicesEnabled:)) {
        eprintln!("mediaDevicesEnabled is not supported by this WebKit");
        return Some(configuration);
    }
    let yes = NSNumber::numberWithBool(true);
    let result = objc2::exception::catch(std::panic::AssertUnwindSafe(|| unsafe {
        let _: () = objc2::msg_send![&*preferences, setValue: &*yes, forKey: &*key];
    }));
    if result.is_err() {
        eprintln!("failed to enable mediaDevicesEnabled");
    }
    Some(configuration)
}

/// WebKitGTK: MediaStream включён по умолчанию, но если сборка системы его выключила,
/// включаем сами. Доступ к микрофону даёт обработчик разрешений окна.
#[cfg(target_os = "linux")]
fn enable_linux_media_stream(window: &WebviewWindow) {
    use webkit2gtk::{SettingsExt, WebViewExt};
    let _ = window.with_webview(|webview| {
        if let Some(settings) = webview.inner().settings() {
            if !settings.enables_media_stream() {
                settings.set_enable_media_stream(true);
            }
        }
    });
}
