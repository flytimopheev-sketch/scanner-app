/* glibc-compat: привязка новых glibc-символов к старым версиям.
 *
 * rustc, собранный на glibc >= 2.35, оставляет в std такие ссылки:
 *   - hypot@GLIBC_2.35 (жёсткая)  -> на glibc 2.34 загрузчик падает;
 *     заменяем вызов на hypot@GLIBC_2.2.5 через -Wl,--wrap=hypot;
 *   - pidfd_spawnp/pidfd_getpid@GLIBC_2.39 (слабые, с fallback в std)
 *     -> даём заглушки с ENOSYS, std использует классический путь spawn.
 *
 * Результат: бинарник требует только glibc >= 2.34 (РЕД ОС 9 / EL9).
 */

/* hypot: реальная реализация из libm старой версии */
__asm__(".symver hypot_compat, hypot@GLIBC_2.2.5");
double hypot_compat(double, double);
double __wrap_hypot(double x, double y) { return hypot_compat(x, y); }

/* pidfd: слабые символы в std проверяются на non-NULL; заглушка
 * возвращает ENOSYS — std откатывается на классический posix_spawn. */
extern int *__errno_location(void);

int pidfd_spawnp(void *pid, void *file, void *file_actions, void *attrp) {
    (void)pid; (void)file; (void)file_actions; (void)attrp;
    *__errno_location() = 38; /* ENOSYS */
    return -1;
}

int pidfd_getpid(int fd) {
    (void)fd;
    *__errno_location() = 38; /* ENOSYS */
    return -1;
}
