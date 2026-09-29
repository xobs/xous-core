typedef __builtin_va_list va_list;

extern int vsnprintf(char *buffer, unsigned long size, const char *format, va_list args);
extern void xous_radio_log(const char *text);

int __esp_radio_printf(const char *format, ...)
{
    char buffer[256];
    va_list args;
    __builtin_va_start(args, format);
    int written = vsnprintf(buffer, sizeof(buffer), format, args);
    __builtin_va_end(args);
    buffer[sizeof(buffer) - 1] = '\0';
    xous_radio_log(buffer);
    return written;
}
