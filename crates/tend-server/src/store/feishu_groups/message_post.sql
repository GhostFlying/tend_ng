-- Existing message rows may have been accepted before losing their receipt.
DROP TRIGGER IF EXISTS issue_group_public_message;
CREATE TRIGGER issue_group_public_message AFTER INSERT ON issue_messages
WHEN NEW.kind IN ('agent','user','relay') AND NOT EXISTS(SELECT 1 FROM issue_group_inbox WHERE local_id=NEW.id)
BEGIN
    INSERT INTO issue_group_outbox(binding,kind,source)
    SELECT id,'message_post',NEW.id FROM issue_group_bindings WHERE issue_id=NEW.issue_id AND state!='stopped';
END;
