#!/usr/bin/env python3
"""Run one test command with two newly owned loopback MinIO buckets; always clean them."""
import os, subprocess, sys, uuid
import boto3
for key in ('AWS_PROFILE', 'AWS_DEFAULT_PROFILE'):
    os.environ.pop(key, None)
client = boto3.client('s3', endpoint_url='http://127.0.0.1:9000',
                      aws_access_key_id='minioadmin', aws_secret_access_key='minioadmin',
                      region_name='us-east-1')
owned = []
try:
    for suffix in ('a', 'b'):
        name = 'p2-owned-' + uuid.uuid4().hex + '-' + suffix
        client.create_bucket(Bucket=name)
        owned.append(name)
    command = sys.argv[1:]
    if command and command[0] == '--':
        command = command[1:]
    subprocess.run(command, env={**os.environ, 'P2_BUCKET_A': owned[0], 'P2_BUCKET_B': owned[1]}, check=True)
finally:
    for name in owned:
        for page in client.get_paginator('list_objects_v2').paginate(Bucket=name):
            for item in page.get('Contents', []):
                client.delete_object(Bucket=name, Key=item['Key'])
        client.delete_bucket(Bucket=name)
