#if BACKSTAGE_E5_FRAME_HOLD
using System;

internal enum E5TaskCleanup { Complete, OwnedTask, Unresolved }

internal sealed class E5PaintTaskCustody
{
    private bool createAttempted, created, deleteAttempted, removed;

    internal bool NeedsInspection { get { return createAttempted && created && !removed; } }

    internal void BeginCreate()
    {
        if (createAttempted) throw new InvalidOperationException("The paint task creation is single use.");
        createAttempted = true;
    }

    internal void ConfirmCreate()
    {
        if (!createAttempted || created)
            throw new InvalidOperationException("The paint task creation result is unexpected.");
        created = true;
    }

    internal E5TaskCleanup Plan(bool taskPresent)
    {
        if (!createAttempted || removed) return E5TaskCleanup.Complete;
        if (!created) return E5TaskCleanup.Unresolved;
        if (deleteAttempted)
        {
            if (taskPresent) return E5TaskCleanup.Unresolved;
            removed = true;
            return E5TaskCleanup.Complete;
        }
        return taskPresent ? E5TaskCleanup.OwnedTask : E5TaskCleanup.Unresolved;
    }

    internal void BeginDelete()
    {
        if (!created || deleteAttempted || removed)
            throw new InvalidOperationException("The paint task removal is not authorized.");
        deleteAttempted = true;
    }
}
#endif
