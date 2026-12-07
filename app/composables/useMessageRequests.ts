import { truncateNodeId } from "~/utils/format";

// Message requests: conversations started by people who aren't contacts
// (and aren't blocked). Shared by the Messages and Contacts pages.
export function useMessageRequests() {
  const { conversationList, deleteConversation, clearRequest } = useDM();
  const { isContact, isBlocked, add: addContact, setBlocked } = useContacts();
  const toast = useToast();

  // A conversation stays a request until its sender is saved as a contact.
  const requests = computed(() =>
    conversationList.value.filter(c => !isBlocked(c.peerId) && c.isRequest && !isContact(c.peerId)));

  const busy = ref<string | null>(null);

  async function acceptRequest(peerId: string) {
    busy.value = peerId;
    try {
      await addContact({
        node_id: peerId,
        display_name: truncateNodeId(peerId),
        added_at: Date.now(),
        last_seen: Date.now(),
        source: "manual",
      });
      clearRequest(peerId);
      toast.add({ title: "Added to contacts", description: "Rename them from the Contacts page." });
    } catch (e) {
      toast.add({ title: "Could not add contact", description: String(e), color: "error" });
    } finally {
      busy.value = null;
    }
  }

  async function blockAndDelete(peerId: string) {
    busy.value = peerId;
    try {
      await setBlocked(peerId, true);
      await deleteConversation(peerId);
      toast.add({ title: "Blocked and deleted" });
    } catch (e) {
      toast.add({ title: "Could not block", description: String(e), color: "error" });
    } finally {
      busy.value = null;
    }
  }

  return { requests, busy, acceptRequest, blockAndDelete };
}
