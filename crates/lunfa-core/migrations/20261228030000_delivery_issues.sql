-- A timeline notice that a message from someone couldn't be read (its envelope didn't
-- decrypt) is a 'group_update' row (a centred line, never unread) with
-- `delivery_issue` = 1. Readers show it as MessageKind::DeliveryIssue.
ALTER TABLE messages ADD COLUMN delivery_issue INTEGER CHECK (delivery_issue = 1);
