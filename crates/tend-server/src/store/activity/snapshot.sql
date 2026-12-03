-- Cover each visible lifetime [version, until_version) by disjoint aligned
-- binary intervals. A page probes just the blocks containing its snapshot,
-- with a keyset seek and page limit inside each block's ordering index.
CREATE TABLE activity_snapshot_blocks (
    version INTEGER NOT NULL, level INTEGER NOT NULL, block INTEGER NOT NULL,
    issue TEXT NOT NULL, pinned INTEGER NOT NULL, at_ms INTEGER NOT NULL,
    received INTEGER NOT NULL, entry INTEGER NOT NULL,
    PRIMARY KEY(version,level,block)
) WITHOUT ROWID;
CREATE INDEX activity_snapshot_page ON activity_snapshot_blocks(issue,level,block,pinned,at_ms,received,entry);

CREATE VIEW activity_index_lifetime AS
SELECT version,until_version,issue,pinned,at_ms,received,entry FROM activity_positions;
CREATE TRIGGER activity_cover_lifetime INSTEAD OF INSERT ON activity_index_lifetime BEGIN
    INSERT INTO activity_snapshot_blocks
    WITH RECURSIVE levels(level,lo,hi) AS (
        SELECT 0,NEW.version,NEW.until_version-1
        UNION ALL
        SELECT level+1,(lo>>1)+(lo&1),(hi-1)>>1 FROM levels
        WHERE (hi IS NULL AND lo>1) OR lo<hi
    ), blocks(level,block) AS (
        -- Peel off unpaired endpoints before combining pairs at the next level.
        SELECT level,lo FROM levels WHERE (lo&1)=1 AND (lo<=hi OR (hi IS NULL AND lo>1))
        UNION ALL SELECT level,hi FROM levels WHERE lo<=hi AND (hi&1)=0
        -- Block zero represents [2^level, infinity). This keeps the storage
        -- for an open lifetime logarithmic in its birth version.
        UNION ALL SELECT level,0 FROM levels WHERE hi IS NULL AND lo=1
    )
    SELECT NEW.version,level,block,NEW.issue,NEW.pinned,NEW.at_ms,NEW.received,NEW.entry FROM blocks;
END;
INSERT INTO activity_index_lifetime SELECT version,until_version,issue,pinned,at_ms,received,entry
FROM activity_positions WHERE visible;
CREATE TRIGGER activity_cover_insert AFTER INSERT ON activity_positions WHEN NEW.visible BEGIN
    INSERT INTO activity_index_lifetime VALUES(NEW.version,NEW.until_version,NEW.issue,NEW.pinned,NEW.at_ms,NEW.received,NEW.entry);
END;
CREATE TRIGGER activity_cover_close AFTER UPDATE OF until_version ON activity_positions
WHEN NEW.visible AND NEW.until_version>0 BEGIN
    DELETE FROM activity_snapshot_blocks WHERE version=NEW.version;
    INSERT INTO activity_index_lifetime VALUES(NEW.version,NEW.until_version,NEW.issue,NEW.pinned,NEW.at_ms,NEW.received,NEW.entry);
END;
