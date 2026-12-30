//! Прокидывает адрес сайта в сборку. По умолчанию — прод.
//! Dev-вариант: `VKS_SITE_URL=https://dev.vkontakte.store`.
//! Тестовая сборка: `VKS_TEST_BUILD=1` — тогда окно читает `VKS_TRAFFIC_LIGHT_Y`.

fn main() {
    let url =
        std::env::var("VKS_SITE_URL").unwrap_or_else(|_| "https://vkontakte.store".to_string());
    if url.chars().any(char::is_control) {
        panic!("VKS_SITE_URL не должен содержать управляющие символы");
    }
    println!("cargo:rustc-env=VKS_SITE_URL={url}");
    println!("cargo:rerun-if-env-changed=VKS_SITE_URL");

    // Флаг только у тестовой сборки: в обычной переменная окружения на кнопки не влияет.
    println!("cargo:rustc-check-cfg=cfg(vks_test_build)");
    println!("cargo:rerun-if-env-changed=VKS_TEST_BUILD");
    if std::env::var("VKS_TEST_BUILD").ok().as_deref() == Some("1") {
        println!("cargo:rustc-cfg=vks_test_build");
    }

    tauri_build::build()
}
