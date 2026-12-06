-- Additive frozen upstream fonts schema: retain every existing row and binary.
CREATE TABLE IF NOT EXISTS "fonts" (
 "id" SERIAL PRIMARY KEY,
 "name" VARCHAR(255) NOT NULL UNIQUE,
 "displayName" VARCHAR(255) NOT NULL,
 "url" TEXT,
 "fileData" BYTEA,
 "isLocal" BOOLEAN NOT NULL DEFAULT false,
 "isSystem" BOOLEAN NOT NULL DEFAULT false,
 "weights" JSON NOT NULL,
 "category" VARCHAR(50) NOT NULL DEFAULT 'sans-serif',
 "sortOrder" INTEGER NOT NULL DEFAULT 0,
 "createdAt" TIMESTAMPTZ(6) NOT NULL DEFAULT now(),
 "updatedAt" TIMESTAMPTZ(6) NOT NULL DEFAULT now()
);
INSERT INTO fonts (name,"displayName",url,"isLocal","isSystem",weights,category,"sortOrder") VALUES
 ('Roboto','Roboto','/fonts/Roboto/font.css',false,false,'[100,200,300,400,500,600,700,800,900]','sans-serif',0),
 ('default','System default',NULL,false,true,'[400]','sans-serif',-1)
ON CONFLICT (name) DO NOTHING;
