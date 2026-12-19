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

/* hypot: самодостаточная реализация без зависимости от libm.
 *
 * Наивный вариант (hypot@GLIBC_2.2.5 через .symver) не работает в CI:
 * rustc ставит glibc-compat.o в КОНЕЦ команды линковщика, а -Wl,--as-needed
 * к тому моменту уже отбрасывает libm (build script не вызывает hypot) —
 * ld отвечает «undefined reference to hypot@GLIBC_2.2.5».
 * Здесь: масштабирование + аппаратный sqrtsd (__builtin_sqrt не создаёт
 * ссылки на libm). Погрешность ~2 ulp, для f64::hypot достаточно. */
double __wrap_hypot(double x, double y) {
    double ax = x < 0 ? -x : x, ay = y < 0 ? -y : y;
    double hi = ax > ay ? ax : ay, lo = ax > ay ? ay : ax;
    if (__builtin_isinf(hi)) return hi; /* hypot(inf, …) = inf */
    if (hi == 0.0) return 0.0;
    double r = lo / hi;
    return hi * __builtin_sqrt(1.0 + r * r);
}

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
