/* Opt-in virtual HID device. Only the write protocol in protocol.h is accepted. */
#define POOL_NX_OPTIN 1
#include <ntifs.h>
#include <wdf.h>
#include <vhf.h>
#include <TraceLoggingProvider.h>

#include "descriptor.h"
#include "lease.h"

C_ASSERT(RM_HID_IOCTL_SUBMIT ==
         CTL_CODE(FILE_DEVICE_UNKNOWN, 0x800, METHOD_BUFFERED, FILE_WRITE_ACCESS));
C_ASSERT(RM_HID_IOCTL_BEGIN ==
         CTL_CODE(FILE_DEVICE_UNKNOWN, 0x801, METHOD_BUFFERED, FILE_WRITE_ACCESS));
C_ASSERT(RM_HID_IOCTL_HEARTBEAT ==
         CTL_CODE(FILE_DEVICE_UNKNOWN, 0x802, METHOD_BUFFERED, FILE_WRITE_ACCESS));
C_ASSERT(RM_HID_IOCTL_INFO ==
         CTL_CODE(FILE_DEVICE_UNKNOWN, 0x803, METHOD_BUFFERED, FILE_WRITE_ACCESS));
C_ASSERT(RM_HID_IOCTL_SUBMIT_NKRO ==
         CTL_CODE(FILE_DEVICE_UNKNOWN, 0x804, METHOD_BUFFERED, FILE_WRITE_ACCESS));
C_ASSERT(RM_HID_BEGIN_SIZE == 4 && sizeof(RM_HID_BEGIN_MAGIC_V2) == RM_HID_BEGIN_SIZE + 1);
C_ASSERT(sizeof(RM_HID_BEGIN_MAGIC_V3) == RM_HID_BEGIN_SIZE + 1);
C_ASSERT(sizeof(RM_HID_BEGIN_MAGIC_V4) == RM_HID_BEGIN_SIZE + 1);
C_ASSERT(sizeof(RM_HID_INFO) == RM_HID_INFO_SIZE);
C_ASSERT(sizeof(RmHidReportDescriptor) <= MAXUSHORT);
C_ASSERT(RM_HID_MOUSE_REPORT_SIZE == 7 && RM_HID_KEYBOARD_REPORT_SIZE == 21);
C_ASSERT(RM_HID_BUTTONS_REPORT_SIZE == 8 && RM_HID_RELATIVE_REPORT_SIZE == 8);
C_ASSERT(RM_HID_CONSUMER_REPORT_SIZE == 2);
C_ASSERT(RM_HID_INPUT_SIZE == 9 && RM_HID_NKRO_INPUT_SIZE == 21);

/* {A4F38E6B-2E1C-4D95-B7A2-19C6E0D483F1} */
TRACELOGGING_DEFINE_PROVIDER(
    LabTraceProvider,
    "Remoteman.HID",
    (0xa4f38e6b, 0x2e1c, 0x4d95, 0xb7, 0xa2, 0x19, 0xc6, 0xe0, 0xd4, 0x83, 0xf1));

static const GUID GUID_DEVINTERFACE_REMOTEMAN_HID = RM_HID_INTERFACE_GUID_INIT;

#define LAB_RELEASE_MAX_RETRIES 5u
#define LAB_RELEASE_RETRY_DELAY_100NS (-20000LL) /* 2 ms relative delay */

typedef struct {
    WDFWAITLOCK Gate;
    WDFTIMER Watchdog;
    VHFHANDLE Vhf;
    BOOLEAN InD0;
    BOOLEAN Failed;
    WDFFILEOBJECT Writer;
    PEPROCESS Process;
    RM_HID_LEASE Lease;
    ULONG SubmitErrors;
    NTSTATUS LastVhfStatus;
} LAB_DEVICE;

WDF_DECLARE_CONTEXT_TYPE_WITH_NAME(LAB_DEVICE, LabGetDevice)

DRIVER_INITIALIZE DriverEntry;
EVT_WDF_DRIVER_UNLOAD LabUnload;
EVT_WDF_DRIVER_DEVICE_ADD LabDeviceAdd;
EVT_WDF_DEVICE_PREPARE_HARDWARE LabPrepare;
EVT_WDF_DEVICE_RELEASE_HARDWARE LabRelease;
EVT_WDF_DEVICE_D0_ENTRY LabD0Entry;
EVT_WDF_DEVICE_D0_EXIT LabD0Exit;
EVT_WDF_DEVICE_FILE_CREATE LabOpen;
EVT_WDF_FILE_CLEANUP LabCleanup;
EVT_WDF_IO_IN_CALLER_CONTEXT LabEnqueue;
EVT_WDF_IO_QUEUE_IO_CANCELED_ON_QUEUE LabCanceled;
EVT_WDF_IO_QUEUE_IO_DEVICE_CONTROL LabIoControl;
EVT_WDF_TIMER LabWatchdog;

static ULONGLONG
LabNow(VOID)
{
    ULONG64 qpc;
    return KeQueryInterruptTimePrecise(&qpc);
}

/* Gate serializes all submissions with file cleanup and PnP transitions.
 * VHF owns buffering. It is safe to reuse the buffer upon return. */
static NTSTATUS
LabSubmit(LAB_DEVICE *lab, PUCHAR input, ULONG reportSize)
{
    HID_XFER_PACKET packet = {0};
    NTSTATUS status;

    packet.reportBufferLen = reportSize;
    packet.reportId = input[0];
    packet.reportBuffer = input;
    status = VhfReadReportSubmit(lab->Vhf, &packet);
    if (!NT_SUCCESS(status)) {
        lab->SubmitErrors++;
        lab->LastVhfStatus = status;
        TraceLoggingWrite(
            LabTraceProvider,
            "VhfSubmitFailed",
            TraceLoggingUInt8(input[0], "ReportId"),
            TraceLoggingUInt32(reportSize, "ReportSize"),
            TraceLoggingHexInt32(status, "Status"));
    }
    return status;
}

static int
LabReleaseReport(void *context, unsigned char *input, size_t length)
{
    LAB_DEVICE *lab = context;
    ULONG size;
    NTSTATUS status;
    ULONG attempt;

    if (lab->Vhf == NULL)
        return 0;
    if (length == RM_HID_NKRO_INPUT_SIZE)
        size = rm_hid_nkro_report_size(input, length);
    else
        size = rm_hid_report_size_ex(input, length, 1);
    if (size == 0)
        return 0;

    for (attempt = 0; attempt <= LAB_RELEASE_MAX_RETRIES; ++attempt) {
        status = LabSubmit(lab, input, size);
        if (NT_SUCCESS(status))
            return 1;
        if (status != STATUS_NO_MORE_ENTRIES && status != STATUS_INSUFFICIENT_RESOURCES)
            break;
        if (attempt < LAB_RELEASE_MAX_RETRIES && KeGetCurrentIrql() == PASSIVE_LEVEL) {
            LARGE_INTEGER delay;
            delay.QuadPart = LAB_RELEASE_RETRY_DELAY_100NS;
            KeDelayExecutionThread(KernelMode, FALSE, &delay);
        }
    }
    return 0;
}

static VOID
LabEndWriterLocked(WDFDEVICE device, PCSTR reason, NTSTATUS triggerStatus)
{
    LAB_DEVICE *lab = LabGetDevice(device);

    if (lab->Writer == NULL)
        return;

    lab->Writer = NULL;
    ObDereferenceObject(lab->Process);
    lab->Process = NULL;

    /* Never hand uncertain state to another writer. If a neutral release
     * report still fails after bounded retries, ask PnP to restart the
     * device so VHF tears down cleanly instead of staying bricked. */
    if (!rm_hid_lease_end(&lab->Lease, LabReleaseReport, lab)) {
        lab->Failed = TRUE;
        TraceLoggingWrite(
            LabTraceProvider,
            "ReleaseFailedRestarting",
            TraceLoggingString(reason, "Reason"),
            TraceLoggingHexInt32(triggerStatus, "TriggerStatus"),
            TraceLoggingHexInt32(lab->LastVhfStatus, "LastVhfStatus"));
        WdfDeviceSetFailed(device, WdfDeviceFailedAttemptRestart);
    } else if (!NT_SUCCESS(triggerStatus)) {
        TraceLoggingWrite(
            LabTraceProvider,
            "WriterRevoked",
            TraceLoggingString(reason, "Reason"),
            TraceLoggingHexInt32(triggerStatus, "Status"));
    }
}

/* A wakeup is only a hint. It may belong to a previous hold or file.
 * Renewals move the deadline without resetting a kernel timer per report. */
_Use_decl_annotations_
VOID
LabWatchdog(WDFTIMER timer)
{
    WDFDEVICE device = (WDFDEVICE)WdfTimerGetParentObject(timer);
    LAB_DEVICE *lab = LabGetDevice(device);
    ULONGLONG remaining;

    WdfWaitLockAcquire(lab->Gate, NULL);
    if (lab->InD0 && lab->Writer != NULL && rm_hid_lease_held(&lab->Lease)) {
        remaining = rm_hid_lease_remaining(&lab->Lease, LabNow());
        if (remaining == 0)
            LabEndWriterLocked(device, "WatchdogTimeout", STATUS_IO_TIMEOUT);
        else
            WdfTimerStart(timer, -(LONGLONG)remaining);
    }
    WdfWaitLockRelease(lab->Gate);
}

_Use_decl_annotations_
VOID
LabOpen(WDFDEVICE device, WDFREQUEST request, WDFFILEOBJECT file)
{
    LAB_DEVICE *lab = LabGetDevice(device);
    WDF_REQUEST_PARAMETERS params;
    PEPROCESS process = IoGetRequestorProcess(WdfRequestWdmGetIrp(request));
    PCUNICODE_STRING name = file != NULL ? WdfFileObjectGetFileName(file) : NULL;
    NTSTATUS status;

    WDF_REQUEST_PARAMETERS_INIT(&params);
    WdfRequestGetParameters(request, &params);
    WdfWaitLockAcquire(lab->Gate, NULL);
    if (WdfRequestGetRequestorMode(request) != UserMode || process == NULL ||
        name == NULL || name->Length != 0 ||
        params.Parameters.Create.SecurityContext == NULL ||
        !(params.Parameters.Create.SecurityContext->DesiredAccess & FILE_WRITE_DATA)) {
        status = STATUS_ACCESS_DENIED;
    } else if (!lab->InD0 || lab->Failed || lab->Vhf == NULL) {
        status = STATUS_DEVICE_NOT_READY;
    } else if (lab->Writer != NULL) {
        status = STATUS_SHARING_VIOLATION;
    } else if (WdfRequestIsCanceled(request)) {
        status = STATUS_CANCELLED;
    } else {
        /* Reject use from another process even if it inherits a handle or
         * reuses the opener's PID. */
        ObReferenceObject(process);
        lab->Process = process;
        lab->Writer = file;
        rm_hid_lease_open(&lab->Lease);
        status = STATUS_SUCCESS;
    }
    WdfWaitLockRelease(lab->Gate);
    WdfRequestComplete(request, status);
}

_Use_decl_annotations_
VOID
LabCleanup(WDFFILEOBJECT file)
{
    WDFDEVICE device = WdfFileObjectGetDevice(file);
    LAB_DEVICE *lab = LabGetDevice(device);

    WdfWaitLockAcquire(lab->Gate, NULL);
    if (lab->Writer == file)
        LabEndWriterLocked(device, "Cleanup", STATUS_SUCCESS);
    WdfWaitLockRelease(lab->Gate);
}

static int
LabOwnsRequestLocked(LAB_DEVICE *lab, WDFREQUEST request)
{
    return WdfRequestGetRequestorMode(request) == UserMode && lab->Writer != NULL &&
           WdfRequestGetFileObject(request) == lab->Writer &&
           IoGetRequestorProcess(WdfRequestWdmGetIrp(request)) == lab->Process;
}

static VOID
LabAbortRequest(WDFDEVICE device, WDFREQUEST request, NTSTATUS status)
{
    LAB_DEVICE *lab = LabGetDevice(device);

    WdfWaitLockAcquire(lab->Gate, NULL);
    if (LabOwnsRequestLocked(lab, request))
        LabEndWriterLocked(device, "Aborted", status);
    WdfWaitLockRelease(lab->Gate);
    WdfRequestComplete(request, status);
}

/* KMDF only notifies EvtIoCanceledOnQueue for previously delivered
 * requests. Hand them back explicitly so cancelling a queued button-up
 * also ends the writer even if the application keeps the handle open. */
_Use_decl_annotations_
VOID
LabEnqueue(WDFDEVICE device, WDFREQUEST request)
{
    NTSTATUS status;

    if (KeGetCurrentIrql() != PASSIVE_LEVEL || WdfRequestGetRequestorMode(request) != UserMode) {
        WdfRequestComplete(request, STATUS_ACCESS_DENIED);
        return;
    }
    status = WdfDeviceEnqueueRequest(device, request);
    if (!NT_SUCCESS(status))
        LabAbortRequest(device, request, status);
}

_Use_decl_annotations_
VOID
LabCanceled(WDFQUEUE queue, WDFREQUEST request)
{
    LabAbortRequest(WdfIoQueueGetDevice(queue), request, STATUS_CANCELLED);
}

static NTSTATUS
LabRevokeLocked(WDFDEVICE device, PCSTR reason, NTSTATUS status)
{
    LabEndWriterLocked(device, reason, status);
    return status;
}

static NTSTATUS
LabQueryInfoLocked(LAB_DEVICE *lab, WDFREQUEST request, size_t outputLength,
                   size_t inputLength, size_t *information)
{
    PVOID buffer = NULL;
    RM_HID_INFO *out = NULL;
    NTSTATUS status;

    if (inputLength != 0 || outputLength != RM_HID_INFO_SIZE)
        return STATUS_INFO_LENGTH_MISMATCH;
    if (lab->Lease.state != RM_HID_NEEDS_BEGIN && lab->Lease.state != RM_HID_READY)
        return STATUS_INVALID_DEVICE_STATE;
    status = WdfRequestRetrieveOutputBuffer(request, RM_HID_INFO_SIZE, &buffer, NULL);
    if (!NT_SUCCESS(status))
        return status;
    out = (RM_HID_INFO *)buffer;

    out->size = RM_HID_INFO_SIZE;
    out->max_abi = 4u;
    out->driver_version = RM_HID_DRIVER_VERSION;
    out->features = RM_HID_FEATURES_ALL;
    out->lease_ms = RM_HID_LEASE_MS;
    out->vhf_vid_pid = ((uint32_t)RM_HID_VENDOR_ID << 16) | (uint32_t)RM_HID_PRODUCT_ID;
    out->submit_errors = (uint32_t)lab->SubmitErrors;
    out->last_vhf_status = (uint32_t)lab->LastVhfStatus;
    *information = RM_HID_INFO_SIZE;
    return STATUS_SUCCESS;
}

static NTSTATUS
LabWriteLocked(WDFDEVICE device, WDFREQUEST request, size_t outputLength,
               size_t inputLength, ULONG code, size_t *information)
{
    LAB_DEVICE *lab = LabGetDevice(device);
    RM_HID_LEASE *lease = &lab->Lease;
    PVOID input = NULL;
    unsigned char nkro[RM_HID_NKRO_INPUT_SIZE];
    PUCHAR wireReport = NULL;
    size_t wireLen = 0;
    size_t expected;
    ULONG reportSize;
    int wasHeld = rm_hid_lease_held(lease);
    NTSTATUS status;

    if (!lab->InD0 || lab->Failed || lab->Vhf == NULL)
        return LabRevokeLocked(device, "NotReady", STATUS_DEVICE_NOT_READY);
    if (wasHeld && rm_hid_lease_remaining(lease, LabNow()) == 0)
        return LabRevokeLocked(device, "TimeoutBeforeWrite", STATUS_IO_TIMEOUT);

    if (code == RM_HID_IOCTL_INFO)
        return LabQueryInfoLocked(lab, request, outputLength, inputLength, information);

    /* Reject known format and sequencing errors before touching VHF,
     * the pending releases or the current deadline. */
    switch (code) {
    case RM_HID_IOCTL_BEGIN:       expected = RM_HID_BEGIN_SIZE; break;
    case RM_HID_IOCTL_HEARTBEAT:   expected = 0; break;
    case RM_HID_IOCTL_SUBMIT:      expected = RM_HID_INPUT_SIZE; break;
    case RM_HID_IOCTL_SUBMIT_NKRO: expected = RM_HID_NKRO_INPUT_SIZE; break;
    default:
        return STATUS_INVALID_DEVICE_REQUEST;
    }
    if (inputLength != expected || outputLength != 0)
        return STATUS_INFO_LENGTH_MISMATCH;
    if (lease->state != (code == RM_HID_IOCTL_BEGIN ? RM_HID_NEEDS_BEGIN : RM_HID_READY))
        return STATUS_INVALID_DEVICE_STATE;
    if (expected != 0) {
        status = WdfRequestRetrieveInputBuffer(request, expected, &input, NULL);
        if (!NT_SUCCESS(status))
            return LabRevokeLocked(device, "InputBuffer", status);
    }
    if (code == RM_HID_IOCTL_BEGIN)
        return rm_hid_lease_begin(lease, input, inputLength) ?
               STATUS_SUCCESS : STATUS_REVISION_MISMATCH;

    if (lease->release_only && code != RM_HID_IOCTL_SUBMIT && code != RM_HID_IOCTL_SUBMIT_NKRO)
        return STATUS_INVALID_DEVICE_STATE;

    if (code == RM_HID_IOCTL_SUBMIT || code == RM_HID_IOCTL_SUBMIT_NKRO) {
        if (code == RM_HID_IOCTL_SUBMIT_NKRO) {
            reportSize = rm_hid_lease_nkro_size(lease, input, inputLength);
            wireReport = (PUCHAR)input;
            wireLen = RM_HID_NKRO_INPUT_SIZE;
        } else {
            reportSize = rm_hid_lease_report_size(lease, input, inputLength);
            if (reportSize == RM_HID_KEYBOARD_6KRO_SIZE &&
                ((const unsigned char *)input)[0] == RM_HID_KEYBOARD_ID) {
                rm_hid_expand_keyboard_6kro((const unsigned char *)input, nkro);
                wireReport = nkro;
                wireLen = RM_HID_NKRO_INPUT_SIZE;
                reportSize = RM_HID_KEYBOARD_REPORT_SIZE;
            } else {
                wireReport = (PUCHAR)input;
                wireLen = RM_HID_INPUT_SIZE;
            }
        }
        if (reportSize == 0)
            return lease->release_only ? STATUS_INVALID_DEVICE_STATE : STATUS_INVALID_PARAMETER;
        if (WdfRequestIsCanceled(request))
            return LabRevokeLocked(device, "CanceledBeforeSubmit", STATUS_CANCELLED);
        if (wasHeld && rm_hid_lease_remaining(lease, LabNow()) == 0)
            return LabRevokeLocked(device, "TimeoutBeforeSubmit", STATUS_IO_TIMEOUT);
        status = LabSubmit(lab, wireReport, reportSize);
        if (!NT_SUCCESS(status))
            return LabRevokeLocked(device, "VhfSubmitFailed", status);
    }

    /* Record any actual acceptance before observing a racing cancellation. */
    if (!rm_hid_lease_renew_len(lease, wireReport, wireLen, LabNow()))
        return LabRevokeLocked(device, "TimeoutAfterSubmit", STATUS_IO_TIMEOUT);
    if (!wasHeld && rm_hid_lease_held(lease))
        WdfTimerStart(lab->Watchdog, WDF_REL_TIMEOUT_IN_MS(RM_HID_LEASE_MS));
    else if (wasHeld && !rm_hid_lease_held(lease))
        WdfTimerStop(lab->Watchdog, FALSE);
    return STATUS_SUCCESS;
}

_Use_decl_annotations_
VOID
LabIoControl(WDFQUEUE queue, WDFREQUEST request, size_t outputLength,
             size_t inputLength, ULONG code)
{
    WDFDEVICE device = WdfIoQueueGetDevice(queue);
    LAB_DEVICE *lab = LabGetDevice(device);
    NTSTATUS status = STATUS_ACCESS_DENIED;
    size_t information = 0;

    WdfWaitLockAcquire(lab->Gate, NULL);
    if (LabOwnsRequestLocked(lab, request)) {
        status = LabWriteLocked(device, request, outputLength, inputLength, code, &information);
        if (!NT_SUCCESS(status) && lab->Writer != NULL && code != RM_HID_IOCTL_INFO)
            rm_hid_lease_rejected(&lab->Lease);
        if (WdfRequestIsCanceled(request)) {
            information = 0;
            status = LabRevokeLocked(device, "CanceledAfterSubmit", STATUS_CANCELLED);
        }
    }
    WdfWaitLockRelease(lab->Gate);
    WdfRequestCompleteWithInformation(request, status, information);
}

_Use_decl_annotations_
NTSTATUS
LabPrepare(WDFDEVICE device, WDFCMRESLIST raw, WDFCMRESLIST translated)
{
    LAB_DEVICE *lab = LabGetDevice(device);
    VHF_CONFIG config;
    VHFHANDLE vhf;
    NTSTATUS status;

    UNREFERENCED_PARAMETER(raw);
    UNREFERENCED_PARAMETER(translated);

    VHF_CONFIG_INIT(&config, WdfDeviceWdmGetDeviceObject(device),
                    (USHORT)sizeof(RmHidReportDescriptor), RmHidReportDescriptor);
    config.VendorID = RM_HID_VENDOR_ID;
    config.ProductID = RM_HID_PRODUCT_ID;
    config.VersionNumber = RM_HID_VERSION_BCD;
    status = VhfCreate(&config, &vhf);
    if (!NT_SUCCESS(status))
        return status;
    status = VhfStart(vhf);
    if (!NT_SUCCESS(status)) {
        VhfDelete(vhf, TRUE);
        return status;
    }

    WdfWaitLockAcquire(lab->Gate, NULL);
    lab->Vhf = vhf;
    lab->Failed = FALSE;
    lab->SubmitErrors = 0;
    lab->LastVhfStatus = STATUS_SUCCESS;
    WdfWaitLockRelease(lab->Gate);
    return STATUS_SUCCESS;
}

_Use_decl_annotations_
NTSTATUS
LabD0Entry(WDFDEVICE device, WDF_POWER_DEVICE_STATE previous)
{
    LAB_DEVICE *lab = LabGetDevice(device);
    NTSTATUS status = STATUS_DEVICE_NOT_READY;

    UNREFERENCED_PARAMETER(previous);
    WdfWaitLockAcquire(lab->Gate, NULL);
    if (lab->Vhf != NULL && !lab->Failed) {
        lab->InD0 = TRUE;
        status = STATUS_SUCCESS;
    }
    WdfWaitLockRelease(lab->Gate);
    return status;
}

static VOID
LabPowerDown(WDFDEVICE device, BOOLEAN release)
{
    LAB_DEVICE *lab = LabGetDevice(device);
    VHFHANDLE vhf = NULL;

    WdfWaitLockAcquire(lab->Gate, NULL);
    lab->InD0 = FALSE;
    LabEndWriterLocked(device, release ? "ReleaseHardware" : "D0Exit", STATUS_SUCCESS);
    if (release) {
        vhf = lab->Vhf;
        lab->Vhf = NULL;
    }
    WdfWaitLockRelease(lab->Gate);

    /* PnP serializes these transitions. No one can arm the timer outside
     * D0. Let a callback waiting on Gate finish before deleting VHF. */
    WdfTimerStop(lab->Watchdog, TRUE);
    if (vhf != NULL)
        VhfDelete(vhf, TRUE);
}

_Use_decl_annotations_
NTSTATUS
LabD0Exit(WDFDEVICE device, WDF_POWER_DEVICE_STATE target)
{
    UNREFERENCED_PARAMETER(target);
    LabPowerDown(device, FALSE);
    return STATUS_SUCCESS;
}

_Use_decl_annotations_
NTSTATUS
LabRelease(WDFDEVICE device, WDFCMRESLIST translated)
{
    UNREFERENCED_PARAMETER(translated);
    LabPowerDown(device, TRUE);
    return STATUS_SUCCESS;
}

_Use_decl_annotations_
NTSTATUS
LabDeviceAdd(WDFDRIVER driver, PWDFDEVICE_INIT init)
{
    DECLARE_CONST_UNICODE_STRING(link, L"\\DosDevices\\RemotemanHidLab");
    DECLARE_CONST_UNICODE_STRING(sddl, L"D:P(A;;GA;;;SY)(A;;GA;;;BA)");
    WDF_PNPPOWER_EVENT_CALLBACKS pnp;
    WDF_FILEOBJECT_CONFIG files;
    WDF_OBJECT_ATTRIBUTES attrs;
    WDF_IO_QUEUE_CONFIG queue;
    WDF_TIMER_CONFIG timer;
    WDFDEVICE device;
    NTSTATUS status;

    UNREFERENCED_PARAMETER(driver);
    WdfDeviceInitSetDeviceType(init, FILE_DEVICE_UNKNOWN);
    WdfDeviceInitSetExclusive(init, TRUE);
    WdfDeviceInitSetCharacteristics(init, FILE_DEVICE_SECURE_OPEN |
                                    FILE_AUTOGENERATED_DEVICE_NAME, TRUE);
    status = WdfDeviceInitAssignSDDLString(init, &sddl);
    if (!NT_SUCCESS(status))
        return status;

    WDF_PNPPOWER_EVENT_CALLBACKS_INIT(&pnp);
    pnp.EvtDevicePrepareHardware = LabPrepare;
    pnp.EvtDeviceReleaseHardware = LabRelease;
    pnp.EvtDeviceD0Entry = LabD0Entry;
    pnp.EvtDeviceD0Exit = LabD0Exit;
    WdfDeviceInitSetPnpPowerEventCallbacks(init, &pnp);
    WDF_FILEOBJECT_CONFIG_INIT(&files, LabOpen, NULL, LabCleanup);
    WdfDeviceInitSetFileObjectConfig(init, &files, WDF_NO_OBJECT_ATTRIBUTES);
    WdfDeviceInitSetIoInCallerContextCallback(init, LabEnqueue);

    WDF_OBJECT_ATTRIBUTES_INIT_CONTEXT_TYPE(&attrs, LAB_DEVICE);
    attrs.ExecutionLevel = WdfExecutionLevelPassive;
    attrs.SynchronizationScope = WdfSynchronizationScopeNone;
    status = WdfDeviceCreate(&init, &attrs, &device);
    if (!NT_SUCCESS(status))
        return status;

    WDF_OBJECT_ATTRIBUTES_INIT(&attrs);
    attrs.ParentObject = device;
    status = WdfWaitLockCreate(&attrs, &LabGetDevice(device)->Gate);
    if (!NT_SUCCESS(status))
        return status;

    WDF_TIMER_CONFIG_INIT(&timer, LabWatchdog);
    timer.AutomaticSerialization = FALSE;
    attrs.ExecutionLevel = WdfExecutionLevelPassive;
    status = WdfTimerCreate(&timer, &attrs, &LabGetDevice(device)->Watchdog);
    if (!NT_SUCCESS(status))
        return status;

    /* Each dispatched request completes inline. Reject input outside D0
     * so it cannot be replayed after a power transition. */
    WDF_IO_QUEUE_CONFIG_INIT_DEFAULT_QUEUE(&queue, WdfIoQueueDispatchSequential);
    queue.PowerManaged = WdfFalse;
    queue.EvtIoDeviceControl = LabIoControl;
    queue.EvtIoCanceledOnQueue = LabCanceled;
    status = WdfIoQueueCreate(device, &queue, WDF_NO_OBJECT_ATTRIBUTES, WDF_NO_HANDLE);
    if (!NT_SUCCESS(status))
        return status;

    status = WdfDeviceCreateDeviceInterface(device, &GUID_DEVINTERFACE_REMOTEMAN_HID, NULL);
    if (!NT_SUCCESS(status))
        return status;
    return WdfDeviceCreateSymbolicLink(device, &link);
}

_Use_decl_annotations_
VOID
LabUnload(WDFDRIVER driver)
{
    UNREFERENCED_PARAMETER(driver);
    TraceLoggingUnregister(LabTraceProvider);
}

_Use_decl_annotations_
NTSTATUS
DriverEntry(PDRIVER_OBJECT driver, PUNICODE_STRING registryPath)
{
    WDF_DRIVER_CONFIG config;
    NTSTATUS status;

    ExInitializeDriverRuntime(DrvRtPoolNxOptIn);
    TraceLoggingRegister(LabTraceProvider);

    WDF_DRIVER_CONFIG_INIT(&config, LabDeviceAdd);
    config.EvtDriverUnload = LabUnload;
    status = WdfDriverCreate(driver, registryPath, WDF_NO_OBJECT_ATTRIBUTES,
                             &config, WDF_NO_HANDLE);
    if (!NT_SUCCESS(status))
        TraceLoggingUnregister(LabTraceProvider);
    return status;
}
