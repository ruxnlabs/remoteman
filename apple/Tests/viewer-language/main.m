// Set live to the built viewer's Contents/Frameworks directory, then run:
// xcrun clang -fobjc-arc -framework Foundation -L"$live" -Wl,-rpath,"$live" \
//   -lRemotemanLive apple/Tests/viewer-language/main.m -o /tmp/test-viewer-language
// /tmp/test-viewer-language
#import <Foundation/Foundation.h>
#include <stdbool.h>

void rm_library_init(const char *);
bool rm_viewer_uses_german(void);
uint64_t rm_settings_revision(void);
char *rm_settings_write(const char *, const char *);

static void check(bool valid, NSString *message) {
    if (!valid) { fprintf(stderr, "%s\n", message.UTF8String); exit(1); }
}

static void setPreferred(NSArray<NSString *> *languages) {
    NSUserDefaults *defaults = NSUserDefaults.standardUserDefaults;
    NSMutableDictionary *domain = [[defaults volatileDomainForName:NSArgumentDomain] mutableCopy];
    domain[@"AppleLanguages"] = languages;
    [defaults setVolatileDomain:domain forName:NSArgumentDomain];
    [NSNotificationCenter.defaultCenter postNotificationName:NSCurrentLocaleDidChangeNotification object:nil];
}

static void choose(const char *value) {
    char *error = rm_settings_write("gpui.language", value);
    if (error) { fprintf(stderr, "%s\n", error); free(error); exit(1); }
}

int main(void) {
    @autoreleasepool {
        NSFileManager *files = NSFileManager.defaultManager;
        NSURL *directory = [files.temporaryDirectory URLByAppendingPathComponent:NSUUID.UUID.UUIDString];
        NSURL *other = [directory URLByAppendingPathComponent:@"other"];
        check([files createDirectoryAtURL:other withIntermediateDirectories:YES attributes:nil error:nil], @"Create test directory");
        rm_library_init(directory.fileSystemRepresentation);
        setPreferred(@[@"fr-CA", @"de-AT", @"en-US"]);
        check(rm_viewer_uses_german(), @"Use the first supported language, including regional German");
        setPreferred(@[@"en-GB", @"de-DE"]);
        check(!rm_viewer_uses_german(), @"Honor English before German");
        setPreferred(@[@"it", @"fr-CA"]);
        check(!rm_viewer_uses_german(), @"Fall back to English");
        __block unsigned changes = 0;
        id observer = [NSNotificationCenter.defaultCenter addObserverForName:@"RemotemanViewerLanguageDidChange"
            object:nil queue:nil usingBlock:^(NSNotification *note) { changes++; }];
        setPreferred(@[@"de-CH"]);
        changes = 0;
        uint64_t revision = rm_settings_revision();
        choose("en");
        check(changes == 1 && rm_settings_revision() > revision, @"Notify native and GPUI windows");
        [NSNotificationCenter.defaultCenter removeObserver:observer];
        check(!rm_viewer_uses_german(), @"Manual English overrides system German");
        rm_library_init(other.fileSystemRepresentation);
        check(rm_viewer_uses_german(), @"A separate state does not inherit the override");
        rm_library_init(directory.fileSystemRepresentation);
        check(!rm_viewer_uses_german(), @"The override survives reloading the saved state");
        choose("system");
        check(rm_viewer_uses_german(), @"Returning to System picks up the current preference");
        NSURL *settings = [directory URLByAppendingPathComponent:@"viewer-settings.plist"];
        check([@{@"gpui.language": @"de"} writeToURL:settings atomically:YES], @"Seed an older German override");
        rm_library_init(directory.fileSystemRepresentation);
        setPreferred(@[@"en-US"]);
        check(!rm_viewer_uses_german(), @"The former German override follows the current system preference");
        char *error = rm_settings_write("gpui.language", "de");
        check(error != NULL, @"German is available through the system preference only");
        free(error);
        check([files removeItemAtURL:directory error:nil], @"Remove test directory");
        puts("Viewer language preferences passed.");
    }
}
