-- MySQL only (8.0.13 and later): functional key part, invisible index, check that is not enforced.
CREATE TABLE audit_entry (
  id BIGINT NOT NULL AUTO_INCREMENT,
  actor VARCHAR(80) NOT NULL,
  detail VARCHAR(200) NULL,
  amount INT NOT NULL DEFAULT 0,
  PRIMARY KEY (id),
  KEY idx_audit_actor_lower ((LOWER(actor))),
  KEY idx_audit_detail (detail(12)) INVISIBLE,
  CONSTRAINT chk_audit_amount CHECK (amount >= 0) NOT ENFORCED
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_general_ci;
