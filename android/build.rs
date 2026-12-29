/// Имя, которое Яндекс показывает в списке устройств аккаунта.
const APP_NAME: &str = "Яндекс Музыка RS";

fn main() {
    println!("cargo:rustc-env=APP_NAME={APP_NAME}");
    // Таблица перемещений в разы меньше. Вид `android+relr` ещё меньше, но с ним библиотека не
    // загрузится на Android 8.
    println!("cargo:rustc-link-arg-cdylib=-Wl,--pack-dyn-relocs=android");
    slint_build::compile("ui/app.slint").unwrap();
}
