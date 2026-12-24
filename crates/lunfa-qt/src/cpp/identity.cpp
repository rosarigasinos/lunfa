// Tells Qt, and Windows, which app this is (D3): see identity.rs.
#include <cstddef>

#include <QtCore/QString>
#include <QtGui/QGuiApplication>

#ifdef _WIN32
#include <windows.h>
#include <shobjidl.h>
#endif

extern "C" void lunfa_set_app_id(const char *id, std::size_t len)
{
    const QString appId = QString::fromUtf8(id, static_cast<qsizetype>(len));
    // Wayland's app_id and X11's _KDE_NET_WM_DESKTOP_FILE come from this: the desktop
    // finds the .desktop file, so the window gets its icon and name and groups with it.
    QGuiApplication::setDesktopFileName(appId);
#ifdef _WIN32
    // The taskbar groups windows by this id, and native toasts will need it.
    SetCurrentProcessExplicitAppUserModelID(reinterpret_cast<const wchar_t *>(appId.utf16()));
#endif
}
