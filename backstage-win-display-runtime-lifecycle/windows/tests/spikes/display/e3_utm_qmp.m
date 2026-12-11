#import <AppKit/AppKit.h>
#import <CoreServices/CoreServices.h>

typedef NSAppleEventDescriptor Descriptor;

static Descriptor *send_command(Descriptor *target, OSType suite, OSType command,
                        Descriptor *subject, Descriptor *configuration) {
    Descriptor *event = [Descriptor appleEventWithEventClass:suite eventID:command
        targetDescriptor:target returnID:kAutoGenerateReturnID transactionID:kAnyTransactionID];
    [event setParamDescriptor:subject forKeyword:keyDirectObject];
    if (configuration) {
        [event setParamDescriptor:configuration forKeyword:'UpCf'];
    }
    NSError *error = nil;
    Descriptor *reply = [event sendEventWithOptions:NSAppleEventSendWaitForReply |
        NSAppleEventSendNeverInteract timeout:15 error:&error];
    if (!reply || [reply paramDescriptorForKeyword:keyErrorNumber].int32Value) {
        NSString *detail = error.localizedDescription ?:
            [reply paramDescriptorForKeyword:keyErrorString].stringValue ?: @"unknown error";
        fprintf(stderr, "UTM command failed: %s\n", detail.UTF8String);
        return nil;
    }
    return reply;
}

static Descriptor *specifier(OSType object, Descriptor *parent, OSType form, Descriptor *key) {
    Descriptor *record = [Descriptor recordDescriptor];
    [record setDescriptor:[Descriptor descriptorWithTypeCode:object] forKeyword:keyAEDesiredClass];
    [record setDescriptor:parent forKeyword:keyAEContainer];
    [record setDescriptor:[Descriptor descriptorWithEnumCode:form] forKeyword:keyAEKeyForm];
    [record setDescriptor:key forKeyword:keyAEKeyData];
    return [record coerceToDescriptorType:typeObjectSpecifier];
}

static Descriptor *property(Descriptor *target, Descriptor *vm, OSType code) {
    Descriptor *subject = specifier(cProperty, vm, formPropertyID,
                                    [Descriptor descriptorWithTypeCode:code]);
    return [send_command(target, kAECoreSuite, kAEGetData, subject, nil)
            paramDescriptorForKeyword:keyDirectObject];
}

static NSArray<NSString *> *argumentStrings(Descriptor *target, Descriptor *vm) {
    Descriptor *config = property(target, vm, 'CoFg');
    Descriptor *entries = [config descriptorForKeyword:'QeAd'];
    if (entries.descriptorType != typeAEList) {
        return nil;
    }
    NSMutableArray<NSString *> *result = [NSMutableArray array];
    for (NSInteger index = 1; index <= entries.numberOfItems; index++) {
        NSString *value = [[entries descriptorAtIndex:index] descriptorForKeyword:'ArSt'].stringValue;
        if (!value) {
            return nil;
        }
        [result addObject:value];
    }
    return result;
}

static Descriptor *arguments(NSArray<NSString *> *values) {
    Descriptor *array = [Descriptor listDescriptor];
    for (NSString *value in values) {
        Descriptor *entry = [Descriptor recordDescriptor];
        [entry setDescriptor:[Descriptor descriptorWithString:value] forKeyword:'ArSt'];
        [array insertDescriptor:entry atIndex:array.numberOfItems + 1];
    }
    Descriptor *configuration = [Descriptor recordDescriptor];
    [configuration setDescriptor:array forKeyword:'QeAd'];
    return configuration;
}

int main(int argc, const char **argv) {
    @autoreleasepool {
        if (argc != 5) {
            fputs("usage: e3-utm-qmp UTM_PID VM_UUID NONCE enable|restore\n", stderr);
            return 64;
        }
        pid_t pid = (pid_t)strtol(argv[1], NULL, 10);
        NSUUID *uuid = [[NSUUID alloc] initWithUUIDString:@(argv[2])];
        NSString *nonce = @(argv[3]);
        NSString *mode = @(argv[4]);
        BOOL enable = [mode isEqualToString:@"enable"];
        NSRunningApplication *app = [NSRunningApplication runningApplicationWithProcessIdentifier:pid];
        if (!uuid || ![app.bundleIdentifier isEqualToString:@"com.utmapp.UTM"] ||
            ![app.bundleURL.path isEqualToString:@"/Applications/UTM.app"] ||
            nonce.length != 12 ||
            [nonce rangeOfCharacterFromSet:
             [[NSCharacterSet characterSetWithCharactersInString:@"0123456789abcdef"] invertedSet]]
             .location != NSNotFound ||
            (!enable && ![mode isEqualToString:@"restore"])) {
            fputs("The exact UTM application PID, clone UUID, nonce and mode are required.\n", stderr);
            return 65;
        }
        Descriptor *target = [Descriptor descriptorWithProcessIdentifier:pid];
        OSStatus permission = AEDeterminePermissionToAutomateTarget(target.aeDesc, 'UTMc', 'UpDt', false);
        if (permission != noErr) {
            fprintf(stderr, "AppleEvent permission unavailable: %d\n", permission);
            return 66;
        }
        Descriptor *vm = specifier('UTMv', [Descriptor nullDescriptor], formUniqueID,
                                    [Descriptor descriptorWithString:uuid.UUIDString]);
        NSString *registered = property(target, vm, 'ID  ').stringValue;
        if (!registered || [registered caseInsensitiveCompare:uuid.UUIDString] != NSOrderedSame ||
            property(target, vm, 'BaKe').enumCodeValue != 'QeMu') {
            fputs("UTM did not resolve the exact QEMU VM UUID.\n", stderr);
            return 67;
        }
        if (property(target, vm, 'StUs').enumCodeValue != 'StSa') {
            fputs("The pinned VM must report stopped.\n", stderr);
            return 67;
        }
        NSArray *privateMonitor = @[@"-name", [@"backstage-e3-" stringByAppendingString:nonce],
            @"-qmp", [NSString stringWithFormat:@"unix:e3-%@.qmp,server=on,wait=off", nonce]];
        NSArray *before = enable ? @[] : privateMonitor;
        NSArray *after = enable ? privateMonitor : @[];
        if (![argumentStrings(target, vm) isEqualToArray:before]) {
            fputs("The pinned VM arguments differ from the expected precondition.\n", stderr);
            return 68;
        }
        if (!send_command(target, 'UTMc', 'UpDt', vm, arguments(after)) ||
            ![argumentStrings(target, vm) isEqualToArray:after]) {
            fputs("Could not verify the updated arguments. Compare the clone plist.\n", stderr);
            return 69;
        }
        printf("%s %s %s\n", uuid.UUIDString.UTF8String, mode.UTF8String, nonce.UTF8String);
        return 0;
    }
}
